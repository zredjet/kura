//! Core ML モデルのダウンロード・SHA-256 検証・コンパイル・原子的配置・ローカル読込・削除・整合確認（M32b-1）。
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

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use super::manifest::{
    ALLOWED_URL_PREFIX, MlModelId, ModelManifest, ModelPackageFormat, all_manifests, manifest,
};
use super::sha256::Sha256;
use super::transport::{ModelCompiler, ModelDownloader, ModelError};
use crate::time::now_ms;

/// 一時ディレクトリ名の一意連番。
static STAGING_SEQ: AtomicU64 = AtomicU64::new(1);

/// `MlModelManager` インスタンスの一意識別連番（別マネージャ予約の誤実行防止）。
static NEXT_MANAGER_ID: AtomicU64 = AtomicU64::new(1);

/// モデル操作（ダウンロード・ローカル読込・削除）の単調増加世代 ID。
static NEXT_RUN_ID: AtomicU64 = AtomicU64::new(1);

/// 導入済みモデルの領収書ファイル名。
const RECEIPT_FILE: &str = "installed.json";

/// 複数プロセス間で起動時掃除と進行中作業を協調させるルートロックファイル名（Level 1）。
const MODELS_LOCK_FILE: &str = ".kura-models.lock";

/// モデル単位のクロスプロセス排他・共有ロックファイル名の接頭辞・接尾辞（Level 2）。
const MODEL_LOCK_PREFIX: &str = ".kura-model-";
const MODEL_LOCK_SUFFIX: &str = ".lock";

/// Level 1 共有ロック待機時のポーリング間隔と最大待機時間（他プロセスの起動時掃除との一時競合のみ）。
const MODELS_LOCK_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(10);
const MODELS_LOCK_MAX_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// `installed.json` の最大読込バイト数（1 MiB）。
const MAX_RECEIPT_BYTES: u64 = 1 << 20;

/// 検証済み Unix ターゲット向けの `O_NOFOLLOW` / `O_NONBLOCK` 定数（`unsafe` なし）。
mod open_flags {
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "arm")
        )
    )))]
    compile_error!(
        "ml_models::manager::open_flags は検証済みターゲット（macOS/iOS・Linux x86_64/aarch64/arm）以外ではビルドできません"
    );

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub const O_NOFOLLOW: i32 = 0x0100;
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub const O_NONBLOCK: i32 = 0x0004;
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub const ELOOP_RAW: i32 = 62;

    #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "arm")))]
    pub const O_NOFOLLOW: i32 = 0o100_000;
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    pub const O_NOFOLLOW: i32 = 0o400_000;
    #[cfg(target_os = "linux")]
    pub const O_NONBLOCK: i32 = 0o4_000;
    #[cfg(target_os = "linux")]
    pub const ELOOP_RAW: i32 = 40;
}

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
enum ActivePhase {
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
struct ActiveTask {
    run_id: u64,
    cancel: Arc<AtomicBool>,
    phase: ActivePhase,
}

#[derive(Debug, Default)]
struct ManagerState {
    active: BTreeMap<MlModelId, ActiveTask>,
    inference_leases: BTreeMap<MlModelId, usize>,
    verified_generations: BTreeMap<MlModelId, String>,
    /// 初回深部検証で破損を検知した導入世代 `(manifest_digest:installed_at, reason)`。
    /// 削除・再導入・再検証成功まで `status()` が誤って `Ready` を返さないよう保持する。
    corrupt_generations: BTreeMap<MlModelId, (String, String)>,
    last_errors: BTreeMap<MlModelId, ModelLastError>,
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

/// `ManagerState::active` の占有を RAII で解放するガード（終端イベント送出より前に必ずドロップする）。
struct ActiveGuard<'a> {
    manager: &'a MlModelManager,
    id: MlModelId,
    run_id: u64,
}

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        let mut st = self.manager.lock_state();
        if st.active.get(&self.id).map(|t| t.run_id) == Some(self.run_id) {
            st.active.remove(&self.id);
        }
    }
}

/// OS ファイルロック（`flock`）の RAII ガード。
///
/// ドロップ時に fd を閉じる前に明示的に `unlock()` を実行することで、
/// 並行スレッドが子プロセス（`--kura-ml-worker` / `ffmpeg` 等）を `fork`→`exec` する一瞬に
/// fd が複製されていても OS ロックが残留するのを防ぐ（`library::lock::LibraryLock::release` と同等）。
struct FlockGuard(File);

impl Drop for FlockGuard {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// `acquire_inference_lease` のロック外検証中に仮リースおよびモデル単位共有ロックを保護し、
/// 失敗・パニック時に確実に戻すガード。
struct LeaseCountGuard<'a> {
    manager: &'a MlModelManager,
    id: MlModelId,
    model_shared_lock: Option<FlockGuard>,
    invalidate_verified_on_drop: bool,
    armed: bool,
}

impl<'a> LeaseCountGuard<'a> {
    fn new(manager: &'a MlModelManager, id: MlModelId) -> Self {
        Self {
            manager,
            id,
            model_shared_lock: None,
            invalidate_verified_on_drop: false,
            armed: true,
        }
    }

    fn set_lock(&mut self, lock: Option<FlockGuard>) {
        self.model_shared_lock = lock;
    }

    fn mark_invalidate_verified(&mut self) {
        self.invalidate_verified_on_drop = true;
    }

    fn into_lock(mut self) -> Option<FlockGuard> {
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

fn decrement_lease(leases: &mut BTreeMap<MlModelId, usize>, id: MlModelId) {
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
    manager: Arc<MlModelManager>,
    manager_id: u64,
    run_id: u64,
    id: MlModelId,
    cancel: Arc<AtomicBool>,
    consumed: bool,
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
    manager: Arc<MlModelManager>,
    id: MlModelId,
    model_dir: PathBuf,
    model_shared_lock: Option<FlockGuard>,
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

/// Core ML モデルの管理主体。アプリ起動ごとに 1 つ保持する。
pub struct MlModelManager {
    manager_id: u64,
    models_dir: PathBuf,
    downloader: Arc<dyn ModelDownloader>,
    compiler: Arc<dyn ModelCompiler>,
    state: Mutex<ManagerState>,
    #[cfg(test)]
    verify_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    #[cfg(test)]
    l1_would_block_hook: Option<Arc<dyn Fn(MlModelId) + Send + Sync>>,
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

    #[cfg(test)]
    pub(crate) fn install_fake_ready_for_test(&self, id: MlModelId) -> InstalledReceipt {
        let m = manifest(id);
        self.ensure_models_dir().unwrap();
        let slug_dir = self.models_dir().join(id.slug());
        fs::create_dir_all(&slug_dir).unwrap();
        if m.format == ModelPackageFormat::PrecompiledMlModelC {
            let target = self.install_target_dir(m);
            let _ = remove_path_no_follow(&target);
            fs::create_dir_all(&target).unwrap();
            for f in m.files {
                let fp = target.join(f.rel_path);
                fs::create_dir_all(fp.parent().unwrap()).unwrap();
                let file = fs::File::create(&fp).unwrap();
                file.set_len(f.size_bytes).unwrap();
            }
            let mut compiled_artifacts = Vec::new();
            let mut total_size = 0u64;
            for b in m.bundles {
                let bdir = target.join(b.compiled_name);
                total_size = total_size.saturating_add(dir_tree_size(&bdir).unwrap());
                compiled_artifacts.push(CompiledArtifactReceipt {
                    name: b.compiled_name.to_string(),
                    sha256: "0".repeat(64),
                });
            }
            let receipt = InstalledReceipt {
                model_id: m.id.id().to_string(),
                manifest_digest: m.manifest_digest(),
                installed_at: crate::time::now_ms(),
                size_bytes: total_size,
                source: InstallSource::LocalImport,
                compiled_artifacts,
            };
            fs::write(
                target.join(RECEIPT_FILE),
                serde_json::to_vec(&receipt).unwrap(),
            )
            .unwrap();
            return receipt;
        }
        let stage = tempfile::tempdir().unwrap();
        for b in m.bundles {
            let bdir = stage.path().join(b.compiled_name);
            fs::create_dir_all(bdir.join("weights")).unwrap();
            fs::write(bdir.join("coremldata.bin"), b"coreml").unwrap();
            fs::write(bdir.join("model.mil"), b"mil").unwrap();
            fs::write(bdir.join("weights/weight.bin"), b"w").unwrap();
        }
        self.finalize_and_install(m, stage.path(), InstallSource::LocalImport, None)
            .unwrap()
    }

    /// 指定モデルの直近失敗記録を返す（成功・キャンセル・再開始で消去される）。
    pub fn last_error(&self, id: MlModelId) -> Option<ModelLastError> {
        self.lock_state().last_errors.get(&id).cloned()
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, ManagerState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 起動時に中断残骸（`.tmp-*`・`.old-*`）を安全に掃除し、2 段階置換途中で落ちた `.old-*` を復元する。
    ///
    /// - Level 1（`<models_dir>/.kura-models.lock`）の非ブロッキング排他ロック（`flock(LOCK_EX | LOCK_NB)`）を
    ///   実取得できたときだけルート `.tmp-*` を掃除し、各モデルディレクトリの掃除・復元へ進む。
    /// - Level 1 排他が `Busy` のときは他プロセスが特定モデルを変更中（Level 1 共有保持中）の可能性があるため、
    ///   非ブロッキング Level 1 共有ロックへフォールバックし、ルート `.tmp-*` はスキップしつつ未競合モデルの
    ///   Level 2 排他掃除・`.old-*` 復元のみを実行する（常に `Level 1 → Level 2` 順序を厳守）。
    /// - 各 `<slug>` は事前に残骸（`.tmp-*` / `.old-*`）の有無を軽量確認し、
    ///   残骸のないモデルには不要な Level 2 排他ロックを取らない。
    /// - `flock` 非対応ファイルシステム（`Ok(None)`）では警告を出して破壊的掃除を安全に見送る。
    pub fn cleanup_stale_staging(&self) -> usize {
        if !self.lock_state().active.is_empty() {
            return 0;
        }
        match fs::symlink_metadata(&self.models_dir) {
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => {
                tracing::warn!(
                    models_dir = %self.models_dir.display(),
                    "モデル保存先が通常ディレクトリではないため起動時掃除を見送ります"
                );
                return 0;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return 0,
            Err(err) => {
                tracing::warn!(
                    %err,
                    models_dir = %self.models_dir.display(),
                    "モデル保存先の状態確認に失敗したため起動時掃除を見送ります"
                );
                return 0;
            }
        }
        let (_root_lock, can_clean_root_tmp) =
            match try_acquire_models_exclusive_lock(&self.models_dir) {
                Ok(Some(guard)) => (guard, true),
                Ok(None) => {
                    tracing::warn!(
                        models_dir = %self.models_dir.display(),
                        "flock 非対応ファイルシステムのため AI モデル起動時掃除を見送ります"
                    );
                    return 0;
                }
                Err(ModelError::Busy(_)) => {
                    match try_acquire_models_shared_lock_nonblocking(&self.models_dir) {
                        Ok(Some(guard)) => (guard, false),
                        Ok(None) => {
                            tracing::warn!(
                                models_dir = %self.models_dir.display(),
                                "flock 非対応ファイルシステムのため AI モデル起動時掃除を見送ります"
                            );
                            return 0;
                        }
                        Err(ModelError::Busy(_)) => return 0,
                        Err(err) => {
                            tracing::warn!(
                                %err,
                                models_dir = %self.models_dir.display(),
                                "AI モデルルートロック取得失敗のため起動時掃除を見送ります"
                            );
                            return 0;
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        %err,
                        models_dir = %self.models_dir.display(),
                        "AI モデルルートロック取得失敗のため起動時掃除を見送ります"
                    );
                    return 0;
                }
            };
        let mut cleaned = 0usize;
        if can_clean_root_tmp {
            cleaned += clean_prefix_children(&self.models_dir, ".tmp-");
        }
        for id in MlModelId::ALL {
            {
                let st = self.lock_state();
                if st.active.contains_key(&id)
                    || st.inference_leases.get(&id).copied().unwrap_or(0) > 0
                {
                    continue;
                }
            }
            let m = manifest(id);
            let slug_dir = self.models_dir.join(id.slug());
            if let Ok(sm) = fs::symlink_metadata(&slug_dir)
                && sm.file_type().is_dir()
                && slug_needs_staging_cleanup(&slug_dir)
            {
                match try_acquire_model_exclusive_lock(&self.models_dir, id) {
                    Ok(Some(_model_excl)) => {
                        cleaned += self.cleanup_slug_staging(&slug_dir, m);
                    }
                    Ok(None) => {
                        tracing::warn!(
                            model = id.id(),
                            models_dir = %self.models_dir.display(),
                            "flock 非対応ファイルシステムのためモデル別起動時掃除を見送ります"
                        );
                    }
                    Err(ModelError::Busy(_)) => {}
                    Err(err) => {
                        tracing::warn!(
                            %err,
                            model = id.id(),
                            models_dir = %self.models_dir.display(),
                            "モデル別ロック取得失敗のため起動時掃除を見送ります"
                        );
                    }
                }
            }
        }
        cleaned
    }

    fn cleanup_slug_staging(&self, slug_dir: &Path, m: &ModelManifest) -> usize {
        let mut cleaned = clean_prefix_children(slug_dir, ".tmp-");
        let Ok(entries) = fs::read_dir(slug_dir) else {
            return cleaned;
        };
        let mut olds: Vec<PathBuf> = entries
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".old-"))
            .map(|e| e.path())
            .collect();
        if olds.is_empty() {
            return cleaned;
        }
        // 新しい連番を優先して検査するため降順ソート
        olds.sort_unstable_by(|a, b| b.cmp(a));

        let target = self.install_target_dir(m);
        match fs::symlink_metadata(&target) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // 2 段階置換（target -> .old-* の直後にクラッシュ）を検知したら有効な .old-* を target へ復元する
                let mut restored_idx: Option<usize> = None;
                for (i, cand) in olds.iter().enumerate() {
                    if read_and_validate_receipt(&self.models_dir, cand, m).is_ok()
                        && fs::rename(cand, &target).is_ok()
                    {
                        sync_dir_best_effort(slug_dir);
                        restored_idx = Some(i);
                        break;
                    }
                }
                for (i, old_path) in olds.iter().enumerate() {
                    if Some(i) == restored_idx {
                        continue;
                    }
                    if remove_path_no_follow(old_path).is_ok() {
                        cleaned += 1;
                    }
                }
            }
            Ok(_) => {
                let target_valid = read_and_validate_receipt(&self.models_dir, &target, m).is_ok();
                for old_path in &olds {
                    if (target_valid
                        || read_and_validate_receipt(&self.models_dir, old_path, m).is_err())
                        && remove_path_no_follow(old_path).is_ok()
                    {
                        cleaned += 1;
                    }
                }
            }
            Err(_) => {}
        }
        cleaned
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

    fn verify_installed_deep_manifest(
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

    fn verify_installed_deep_manifest_mon(
        &self,
        m: &ModelManifest,
        mon: Option<&dyn kura_engine::Monitor>,
    ) -> Result<InstalledReceipt, ModelError> {
        let res = (|| -> Result<InstalledReceipt, ModelError> {
            let target = self.install_target_dir(m);
            let receipt = read_and_validate_receipt(&self.models_dir, &target, m)
                .map_err(ModelError::Corrupt)?;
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

    fn import_local_manifest<F>(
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

    fn execute_download_manifest_body<F>(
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

    fn copy_and_verify_manifest_files<F>(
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

    fn compile_staged_bundles<F>(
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

    fn finalize_and_install(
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
                        reason: "古いバージョンまたは不完全なモデルファイルが残っています".into(),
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

    fn create_staging_dir(&self, m: &ModelManifest) -> Result<PathBuf, ModelError> {
        let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            self.models_dir
                .join(format!(".tmp-{}-{}-{seq}", m.id.slug(), std::process::id()));
        create_dir_0700(&dir)?;
        Ok(dir)
    }

    fn update_active_phase(&self, id: MlModelId, run_id: u64, phase: ActivePhase) {
        let mut st = self.lock_state();
        if let Some(task) = st.active.get_mut(&id)
            && task.run_id == run_id
        {
            task.phase = phase;
        }
    }

    fn acquire_mutation_lock(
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

    fn record_terminal_error<T>(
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

#[derive(Clone, Copy)]
struct RunCtx<'a> {
    run_id: u64,
    action: ModelActionKind,
    cancel: &'a AtomicBool,
}

fn build_terminal_event<T>(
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

fn is_canceled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|c| c.load(Ordering::Acquire))
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn open_regular_nofollow(path: &Path) -> Result<File, ModelError> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(open_flags::O_NOFOLLOW | open_flags::O_NONBLOCK)
        .open(path)
        .map_err(|e| {
            if e.raw_os_error() == Some(open_flags::ELOOP_RAW) {
                ModelError::Invalid(format!(
                    "シンボリックリンクは読み込めません: {}",
                    path.display()
                ))
            } else {
                ModelError::Io(e)
            }
        })?;
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(ModelError::Invalid(format!(
            "通常ファイルではありません: {}",
            path.display()
        )));
    }
    Ok(file)
}

fn sha256_file_bounded(
    path: &Path,
    expected_len: u64,
    cancel: Option<&AtomicBool>,
) -> Result<String, ModelError> {
    sha256_file_bounded_mon(path, expected_len, cancel, None)
}

fn sha256_file_bounded_mon(
    path: &Path,
    expected_len: u64,
    cancel: Option<&AtomicBool>,
    mon: Option<&dyn kura_engine::Monitor>,
) -> Result<String, ModelError> {
    let mut file = open_regular_nofollow(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 << 10];
    let mut total = 0u64;
    loop {
        if is_canceled(cancel) || mon.is_some_and(|m| m.canceled()) {
            return Err(ModelError::Canceled);
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > expected_len {
            return Err(ModelError::Limit(format!(
                "ファイルサイズが想定上限（{expected_len} バイト）を超えました"
            )));
        }
        hasher.update(&buf[..n]);
    }
    if total != expected_len {
        return Err(ModelError::Corrupt(format!(
            "ファイルサイズが一致しません（期待 {expected_len}、実測 {total} バイト）"
        )));
    }
    Ok(hasher.finalize_hex())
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
    let rf = open_regular_nofollow(&receipt_path)
        .map_err(|e| format!("installed.json を開けません: {e}"))?;
    let mut raw = Vec::new();
    rf.take(MAX_RECEIPT_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(|e| format!("installed.json を読めません: {e}"))?;
    if raw.is_empty() || (raw.len() as u64) > MAX_RECEIPT_BYTES {
        return Err("installed.json のサイズが上限を超えています".into());
    }

    let receipt: InstalledReceipt =
        serde_json::from_slice(&raw).map_err(|e| format!("installed.json が壊れています: {e}"))?;
    if receipt.model_id != m.id.id() {
        return Err("installed.json のモデル ID が一致しません".into());
    }
    if receipt.manifest_digest != m.manifest_digest() {
        return Err("installed.json のマニフェストバージョンが一致しません".into());
    }
    if receipt.compiled_artifacts.len() != m.bundles.len() {
        return Err("導入済みバンドル数が一致しません".into());
    }
    let mut seen_names = BTreeSet::new();
    for art in &receipt.compiled_artifacts {
        if !is_valid_sha256_hex(&art.sha256) {
            return Err(format!("{} の検証ダイジェスト形式が不正です", art.name));
        }
        if !seen_names.insert(art.name.as_str()) {
            return Err(format!("{} の検証記録が重複しています", art.name));
        }
    }

    let mut actual_total_size = 0u64;
    for bundle in m.bundles {
        if !seen_names.contains(bundle.compiled_name) {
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
        actual_total_size = actual_total_size
            .saturating_add(dir_tree_size(&bundle_dir).map_err(|e| e.to_string())?);
    }

    if actual_total_size != receipt.size_bytes {
        return Err(format!(
            "導入済みモデルの総サイズが領収書と一致しません（期待 {}、実測 {} バイト）",
            receipt.size_bytes, actual_total_size
        ));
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

/// コンパイル済み `.mlmodelc` バンドルとして最低限必要なファイル構造（グラフ＋重み）を検証する。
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
    let has_weights = ["weights/weight.bin", "model.espresso.weights"]
        .iter()
        .any(|rel| {
            safe_join_rel(bundle_dir, rel).is_ok_and(|p| {
                fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_file() && m.len() > 0)
            })
        });
    if !has_weights {
        return Err(ModelError::Corrupt(format!(
            "{label} にモデル重みファイル（weights/weight.bin 等）が見つかりません"
        )));
    }
    Ok(())
}

/// ローカル読込元ディレクトリからマニフェスト全ファイルを解決できる基準ディレクトリを探す（シンボリックリンク非追従）。
fn resolve_manifest_base(source_path: &Path, m: &ModelManifest) -> Result<PathBuf, ModelError> {
    let has_all_regular = |root: &Path| {
        m.files.iter().all(|f| {
            safe_join_rel(root, f.rel_path).is_ok_and(|p| {
                fs::symlink_metadata(&p).is_ok_and(|meta| meta.file_type().is_file())
            })
        })
    };
    // ケース 1: `source_path` が直接全 rel_path を含む親フォルダ
    if has_all_regular(source_path) {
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
            && has_all_regular(parent)
        {
            return Ok(parent.to_path_buf());
        }
    }
    let expected_names: Vec<&str> = match m.format {
        ModelPackageFormat::MlPackageCompile => m
            .bundles
            .iter()
            .filter_map(|b| b.source_mlpackage)
            .collect(),
        ModelPackageFormat::PrecompiledMlModelC => {
            m.bundles.iter().map(|b| b.compiled_name).collect()
        }
    };
    Err(ModelError::Invalid(format!(
        "{} の検証可能なソースフォルダが見つかりません（期待: {}）",
        m.display_name,
        expected_names.join(" / ")
    )))
}

fn copy_file_with_sha256(
    src: &Path,
    dst: &Path,
    expected_len: u64,
    cancel: &AtomicBool,
) -> Result<String, ModelError> {
    let mut reader = open_regular_nofollow(src)?;
    let mut writer = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dst)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 << 10];
    let mut total = 0u64;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(ModelError::Canceled);
        }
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
    writer.sync_all()?;
    Ok(hasher.finalize_hex())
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
fn hash_directory_tree_cancellable(
    root: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<String, ModelError> {
    hash_directory_tree_mon(root, cancel, None)
}

fn hash_directory_tree_mon(
    root: &Path,
    cancel: Option<&AtomicBool>,
    mon: Option<&dyn kura_engine::Monitor>,
) -> Result<String, ModelError> {
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for entry in WalkDir::new(root).follow_links(false) {
        if is_canceled(cancel) || mon.is_some_and(|m| m.canceled()) {
            return Err(ModelError::Canceled);
        }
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
    let mut buf = [0u8; 64 << 10];
    for (rel, path) in files {
        if is_canceled(cancel) || mon.is_some_and(|m| m.canceled()) {
            return Err(ModelError::Canceled);
        }
        let mut f = open_regular_nofollow(&path)?;
        let expected_size = f.metadata()?.len();
        let mut fh = Sha256::new();
        let mut read_bytes = 0u64;
        loop {
            if is_canceled(cancel) || mon.is_some_and(|m| m.canceled()) {
                return Err(ModelError::Canceled);
            }
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            read_bytes = read_bytes.saturating_add(n as u64);
            fh.update(&buf[..n]);
        }
        if read_bytes != expected_size {
            return Err(ModelError::Corrupt(format!(
                "ファイル {rel} の読込サイズが変化しました"
            )));
        }
        let file_sha = fh.finalize_hex();
        hasher.update(rel.as_bytes());
        hasher.update(b"\t");
        hasher.update(file_sha.as_bytes());
        hasher.update(b"\t");
        hasher.update(read_bytes.to_string().as_bytes());
        hasher.update(b"\n");
    }
    Ok(hasher.finalize_hex())
}

fn dir_tree_size(root: &Path) -> Result<u64, ModelError> {
    let mut total = 0u64;
    for entry in WalkDir::new(root).follow_links(false) {
        let entry =
            entry.map_err(|e| ModelError::Corrupt(format!("サイズ集計に失敗しました: {e}")))?;
        if entry.file_type().is_symlink() {
            return Err(ModelError::Corrupt(
                "モデル内にシンボリックリンクが含まれています".into(),
            ));
        }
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

/// ステージング内の全ファイルとディレクトリを `fsync` して電源断時の整合性（`NFR-08`）を担保する。
fn fsync_tree(root: &Path, cancel: Option<&AtomicBool>) -> Result<(), ModelError> {
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    for entry in WalkDir::new(root).follow_links(false) {
        if is_canceled(cancel) {
            return Err(ModelError::Canceled);
        }
        let entry = entry.map_err(|e| ModelError::Corrupt(format!("永続化走査失敗: {e}")))?;
        if entry.file_type().is_symlink() {
            return Err(ModelError::Corrupt(
                "ステージング内にシンボリックリンクが含まれています".into(),
            ));
        }
        if entry.file_type().is_file() {
            files.push(entry.path().to_path_buf());
        } else if entry.file_type().is_dir() {
            dirs.push(entry.path().to_path_buf());
        }
    }
    for file_path in files {
        if is_canceled(cancel) {
            return Err(ModelError::Canceled);
        }
        let f = open_regular_nofollow(&file_path)?;
        f.sync_all()?;
    }
    // 深いディレクトリから親へ向かって同期する
    dirs.reverse();
    for dir_path in dirs {
        if is_canceled(cancel) {
            return Err(ModelError::Canceled);
        }
        sync_dir_best_effort(&dir_path);
    }
    Ok(())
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
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => match create_dir_0700(&cur) {
                Ok(()) => {}
                Err(ae) if ae.kind() == std::io::ErrorKind::AlreadyExists => {
                    let meta = fs::symlink_metadata(&cur)?;
                    if !meta.file_type().is_dir() {
                        return Err(ModelError::Invalid(format!(
                            "経路 {} が通常ディレクトリではありません",
                            cur.display()
                        )));
                    }
                }
                Err(err) => return Err(ModelError::Io(err)),
            },
            Err(e) => return Err(ModelError::Io(e)),
        }
    }
    Ok(())
}

fn clean_prefix_children(dir: &Path, prefix: &str) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut count = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if s.starts_with(prefix) && remove_path_no_follow(&entry.path()).is_ok() {
            count += 1;
        }
    }
    count
}

fn slug_needs_staging_cleanup(slug_dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(slug_dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if s.starts_with(".tmp-") || s.starts_with(".old-") {
            return true;
        }
    }
    false
}

fn models_lock_path(models_dir: &Path) -> PathBuf {
    models_dir.join(MODELS_LOCK_FILE)
}

fn model_lock_path(models_dir: &Path, id: MlModelId) -> PathBuf {
    models_dir.join(format!(
        "{MODEL_LOCK_PREFIX}{}{MODEL_LOCK_SUFFIX}",
        id.slug()
    ))
}

fn verify_models_dir_is_dir(models_dir: &Path) -> Result<(), ModelError> {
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
fn verify_lock_file_identity(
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
fn open_regular_lock_file_create(models_dir: &Path, lock_path: &Path) -> Result<File, ModelError> {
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
fn open_regular_lock_file_existing(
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

/// OS 別に `flock` 非対応エラーのみを判定する（`ENOLCK` 等の一時／資源枯渇エラーは絶対に呑み込まない）。
fn is_flock_unsupported(err: &std::io::Error) -> bool {
    if err.kind() == std::io::ErrorKind::Unsupported {
        return true;
    }
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    {
        // ENOTSUP (45), ENOSYS (78), EOPNOTSUPP (102) のみ。ENOLCK (77)・EALREADY (37)・EMULTIHOP (95) は除外
        matches!(err.raw_os_error(), Some(45 | 78 | 102))
    }
    #[cfg(target_os = "linux")]
    {
        // ENOSYS (38), EOPNOTSUPP/ENOTSUP (95) のみ。ENOLCK (37) 等は除外
        matches!(err.raw_os_error(), Some(38 | 95))
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "linux"
    )))]
    {
        false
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
fn try_acquire_models_exclusive_lock(models_dir: &Path) -> Result<Option<FlockGuard>, ModelError> {
    let lock_path = models_lock_path(models_dir);
    let file = open_regular_lock_file_create(models_dir, &lock_path)?;
    try_flock_exclusive(models_dir, &lock_path, file, || {
        "別プロセスが AI モデルを操作中のため一時掃除を見送ります".into()
    })
}

/// Level 1（`.kura-models.lock`）の単発非ブロッキング共有ロック（起動時掃除の個別モデル復元フォールバック用）。
fn try_acquire_models_shared_lock_nonblocking(
    models_dir: &Path,
) -> Result<Option<FlockGuard>, ModelError> {
    let lock_path = models_lock_path(models_dir);
    let file = open_regular_lock_file_create(models_dir, &lock_path)?;
    try_flock_shared(models_dir, &lock_path, file, || {
        "別プロセスが AI モデルの起動時掃除を実行中のため見送ります".into()
    })
}

/// Level 1（`.kura-models.lock`）のキャンセル可能ポーリング共有ロック（変更操作用）。
fn acquire_models_shared_lock_cancellable(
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
fn try_acquire_model_exclusive_lock(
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
fn try_acquire_model_shared_lock_for_read(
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
struct ModelMutationLock {
    _model_exclusive: Option<FlockGuard>,
    _models_shared: Option<FlockGuard>,
}

impl ModelMutationLock {
    fn acquire(models_dir: &Path, id: MlModelId, cancel: &AtomicBool) -> Result<Self, ModelError> {
        Self::acquire_with_timeout(models_dir, id, cancel, MODELS_LOCK_MAX_WAIT)
    }

    fn acquire_with_timeout(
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
    fn acquire_with_timeout_and_hook(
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

fn sync_dir_best_effort(dir: &Path) {
    if let Ok(f) = OpenOptions::new()
        .read(true)
        .custom_flags(open_flags::O_NOFOLLOW | open_flags::O_NONBLOCK)
        .open(dir)
    {
        let _ = f.sync_all();
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;
    use crate::ml_models::manifest::{CompiledBundleSpec, ModelFileSpec};
    use crate::ml_models::sha256::sha256_hex;
    use crate::ml_models::transport::{DownloadResult, NoopModelCompiler, NoopModelDownloader};

    const TEST_SYNC_TIMEOUT: Duration = Duration::from_secs(10);

    /// `Barrier::wait()` の無期限待機を避け、パニックや早期失敗でもワーカースレッドを自動解放する RAII ガード。
    struct ReleaseGuard(Option<mpsc::SyncSender<()>>);

    impl ReleaseGuard {
        fn new(tx: mpsc::SyncSender<()>) -> Self {
            Self(Some(tx))
        }

        fn release(mut self) {
            if let Some(tx) = self.0.take() {
                let _ = tx.send(());
            }
        }
    }

    impl Drop for ReleaseGuard {
        fn drop(&mut self) {
            if let Some(tx) = self.0.take() {
                let _ = tx.send(());
            }
        }
    }

    /// テスト用コンパイラ：`.mlpackage` から最小の疑似 `.mlmodelc` 構造を作成する。
    struct FakeCompiler {
        fail: bool,
        cancel_during: Option<Arc<AtomicBool>>,
    }

    impl FakeCompiler {
        fn ok() -> Self {
            Self {
                fail: false,
                cancel_during: None,
            }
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
            if let Some(flag) = &self.cancel_during {
                flag.store(true, Ordering::Release);
            }
            Ok(())
        }
    }

    /// テスト用ダウンローダ：URL に対して任意バイト列（または異常）を書き込む。
    #[derive(Default)]
    struct FakeDownloader {
        payloads: HashMap<String, Vec<u8>>,
        oversize_url: Option<String>,
        slow_ms: u64,
        on_start_tx: Option<Mutex<Option<mpsc::SyncSender<()>>>>,
        on_release_rx: Option<Mutex<mpsc::Receiver<()>>>,
        gate_fired: AtomicBool,
    }

    impl ModelDownloader for FakeDownloader {
        fn download_file(
            &self,
            url: &str,
            dest: &Path,
            expected_bytes: u64,
            on_progress: &mut (dyn FnMut(u64, u64) + Send),
            cancel: &AtomicBool,
        ) -> Result<DownloadResult, ModelError> {
            if (self.on_start_tx.is_some() || self.on_release_rx.is_some())
                && !self.gate_fired.swap(true, Ordering::AcqRel)
            {
                if let Some(tx_slot) = &self.on_start_tx
                    && let Some(tx) = tx_slot.lock().unwrap().take()
                {
                    let _ = tx.send(());
                }
                if let Some(rx_slot) = &self.on_release_rx {
                    let rx = rx_slot.lock().unwrap();
                    let _ = rx.recv_timeout(TEST_SYNC_TIMEOUT);
                }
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

    fn is_lock_file_name(name: &str) -> bool {
        name == MODELS_LOCK_FILE
            || (name.starts_with(MODEL_LOCK_PREFIX) && name.ends_with(MODEL_LOCK_SUFFIX))
    }

    fn non_lock_entries(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| !is_lock_file_name(n))
            .collect()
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
        manager
            .finalize_and_install(m, stage.path(), InstallSource::LocalImport, None)
            .unwrap()
    }

    fn make_tiny_pkg_manifest() -> (ModelManifest, Vec<u8>, Vec<u8>) {
        let manifest_bytes = b"{\"fileFormatVersion\":\"1.0.0\"}".to_vec();
        let weight_bytes = b"fake-lama-weights-payload-1234567890".to_vec();
        let manifest_sha: &'static str = Box::leak(sha256_hex(&manifest_bytes).into_boxed_str());
        let weight_sha: &'static str = Box::leak(sha256_hex(&weight_bytes).into_boxed_str());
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
        let m = ModelManifest {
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
        (m, manifest_bytes, weight_bytes)
    }

    fn make_tiny_precompiled_manifest() -> (ModelManifest, Vec<u8>, Vec<u8>, Vec<u8>) {
        let cm_bytes = b"precompiled-coremldata".to_vec();
        let mil_bytes = b"program(1.3) { func main() {} }".to_vec();
        let w_bytes = b"precompiled-weights-payload".to_vec();
        let cm_sha: &'static str = Box::leak(sha256_hex(&cm_bytes).into_boxed_str());
        let mil_sha: &'static str = Box::leak(sha256_hex(&mil_bytes).into_boxed_str());
        let w_sha: &'static str = Box::leak(sha256_hex(&w_bytes).into_boxed_str());
        let files: &'static [ModelFileSpec] = Box::leak(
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
                ModelFileSpec {
                    rel_path: "pre.mlmodelc/weights/weight.bin",
                    url: "https://huggingface.co/test/pre/resolve/fedcba9876543210fedcba9876543210fedcba98/pre.mlmodelc/weights/weight.bin",
                    size_bytes: w_bytes.len() as u64,
                    sha256: w_sha,
                },
            ]
            .into_boxed_slice(),
        );
        let bundles: &'static [CompiledBundleSpec] = Box::leak(
            vec![CompiledBundleSpec {
                source_mlpackage: None,
                compiled_name: "pre.mlmodelc",
                compute_units: "cpuAndGPU",
            }]
            .into_boxed_slice(),
        );
        let m = ModelManifest {
            id: MlModelId::BiRefNet,
            display_name: "Pre Test",
            summary: "test",
            format: ModelPackageFormat::PrecompiledMlModelC,
            license: "MIT",
            license_notice: None,
            upstream_repo: "https://huggingface.co/test/pre",
            commit_sha: "fedcba9876543210fedcba9876543210fedcba98",
            bundles,
            files,
            estimated_disk_bytes: 128,
        };
        (m, cm_bytes, mil_bytes, w_bytes)
    }

    #[test]
    fn sha256_mismatch_aborts_and_leaves_zero_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");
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
        assert!(mgr.last_error(MlModelId::BiRefNet).is_some());
        assert!(non_lock_entries(&models_dir).is_empty());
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
        assert!(non_lock_entries(&models_dir).is_empty());
    }

    #[test]
    fn mid_download_cancel_and_concurrent_download_rejection() {
        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");
        let (start_tx, start_rx) = mpsc::sync_channel(1);
        let dl = FakeDownloader {
            slow_ms: 5_000,
            on_start_tx: Some(Mutex::new(Some(start_tx))),
            ..FakeDownloader::default()
        };
        let mgr = Arc::new(MlModelManager::new(
            models_dir.clone(),
            Arc::new(dl),
            Arc::new(FakeCompiler::ok()),
        ));

        let mgr_bg = Arc::clone(&mgr);
        let t = std::thread::spawn(move || mgr_bg.download(MlModelId::Lama, |_| {}));

        start_rx
            .recv_timeout(TEST_SYNC_TIMEOUT)
            .expect("worker did not enter download_file in time");

        let dup = mgr.download(MlModelId::Lama, |_| {}).unwrap_err();
        assert!(matches!(dup, ModelError::Busy(_)), "{dup:?}");
        let del = mgr.delete(MlModelId::Lama).unwrap_err();
        assert!(matches!(del, ModelError::Busy(_)), "{del:?}");
        assert!(matches!(
            mgr.status(MlModelId::Lama),
            MlModelStatus::Downloading { .. }
        ));

        assert!(mgr.cancel(MlModelId::Lama));
        let res = t.join().unwrap();
        assert!(matches!(res, Err(ModelError::Canceled)), "{res:?}");
        assert_eq!(mgr.status(MlModelId::Lama), MlModelStatus::NotInstalled);
        assert!(non_lock_entries(&models_dir).is_empty());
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
        assert!(matches!(
            mgr.status(MlModelId::Lama),
            MlModelStatus::Ready { .. }
        ));
    }

    /// 2 段階置換（target -> .old-* の直後）でクラッシュしたとき `cleanup_stale_staging` が `.old-*` を
    /// 削除せず `target` へ復元すること（Codex H3 / Claude L1）。
    #[test]
    fn startup_cleanup_restores_valid_old_backup_when_target_missing() {
        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");
        let mgr = MlModelManager::new(
            models_dir.clone(),
            Arc::new(NoopModelDownloader),
            Arc::new(NoopModelCompiler),
        );
        install_fake_ready(&mgr, MlModelId::Lama);
        let m = manifest(MlModelId::Lama);
        let target = mgr.install_target_dir(m);
        let slug_dir = models_dir.join(MlModelId::Lama.slug());
        let old_backup = slug_dir.join(".old-12345-1");
        // 置換途中でクラッシュした状態を再現：target を .old-* へ移動した直後
        fs::rename(&target, &old_backup).unwrap();
        assert_eq!(mgr.status(MlModelId::Lama), MlModelStatus::NotInstalled);

        let _cleaned = mgr.cleanup_stale_staging();
        assert!(target.is_dir(), "有効な .old-* が target へ復元されること");
        assert!(!old_backup.exists());
        assert!(matches!(
            mgr.status(MlModelId::Lama),
            MlModelStatus::Ready { .. }
        ));
    }

    /// 終端イベント受信時点で `ActiveGuard` および Level 1 / Level 2 の OS ロックが既に解放され、
    /// `status()`・`reserve_download`・別マネージャからの Level 1 排他・Level 2 `delete` が即座に成功すること
    /// （Gemini H1 / Codex M1 / Claude M1・PR #60 強化）。
    #[test]
    fn terminal_event_fires_after_active_guard_drop_so_status_and_reserve_succeed() {
        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");
        let m = manifest(MlModelId::BiRefNet);
        let mut dl = FakeDownloader::default();
        dl.payloads.insert(
            m.files[0].url.to_string(),
            vec![0x99; m.files[0].size_bytes as usize],
        );
        let mgr = Arc::new(MlModelManager::new(
            models_dir.clone(),
            Arc::new(dl),
            Arc::new(FakeCompiler::ok()),
        ));

        let resv = mgr.reserve_download(MlModelId::BiRefNet).unwrap();
        let expected_run_id = resv.run_id();
        let mgr_obs = Arc::clone(&mgr);
        let models_dir_obs = models_dir;
        let saw_terminal_unlocked = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&saw_terminal_unlocked);
        let err = mgr
            .run_reserved_download(resv, move |ev| {
                assert_eq!(ev.run_id, expected_run_id);
                if ev.phase == ModelProgressPhase::Failed {
                    // ActiveGuard と ModelMutationLock（Level 1 / Level 2 OS ロック）が解放済みであること
                    let l1_excl = try_acquire_models_exclusive_lock(&models_dir_obs)
                        .expect("Level 1 OS lock should already be released before terminal event");
                    assert!(
                        l1_excl.is_some(),
                        "expected real Level 1 OS exclusive lock ownership"
                    );
                    drop(l1_excl);

                    let mgr2 = MlModelManager::new(
                        models_dir_obs.clone(),
                        Arc::new(NoopModelDownloader),
                        Arc::new(NoopModelCompiler),
                    );
                    mgr2.delete(MlModelId::BiRefNet)
                        .expect("Level 2 OS lock should already be released before terminal event");

                    assert_eq!(
                        mgr_obs.status(MlModelId::BiRefNet),
                        MlModelStatus::NotInstalled
                    );
                    let next_resv = mgr_obs.reserve_download(MlModelId::BiRefNet).unwrap();
                    assert!(next_resv.run_id() > expected_run_id);
                    drop(next_resv);
                    flag.store(true, Ordering::Release);
                }
            })
            .unwrap_err();
        assert!(matches!(err, ModelError::DigestMismatch { .. }));
        assert!(saw_terminal_unlocked.load(Ordering::Acquire));
    }

    /// コンパイル中・コピー中キャンセルで配置されずステージングが完全掃除されること（Codex H2 / Gemini M3）。
    #[test]
    fn cancel_during_compile_and_local_copy_aborts_before_install() {
        let (tiny_m, manifest_bytes, weight_bytes) = make_tiny_pkg_manifest();
        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");

        // 1. コンパイル中に cancel が立った場合、finalize/rename せず Canceled + 残骸 0
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let mut dl = FakeDownloader::default();
        dl.payloads
            .insert(tiny_m.files[0].url.to_string(), manifest_bytes.clone());
        dl.payloads
            .insert(tiny_m.files[1].url.to_string(), weight_bytes.clone());
        let mgr = MlModelManager::new(
            models_dir.clone(),
            Arc::new(dl),
            Arc::new(FakeCompiler {
                fail: false,
                cancel_during: Some(Arc::clone(&cancel_flag)),
            }),
        );
        let err = mgr
            .execute_download_manifest_body(&tiny_m, 1, &cancel_flag, &mut |_| {})
            .unwrap_err();
        assert!(matches!(err, ModelError::Canceled), "{err:?}");
        assert!(!mgr.install_target_dir(&tiny_m).exists());
        assert!(non_lock_entries(&models_dir).is_empty());

        // 2. copy_file_with_sha256 中にキャンセル済みなら即 Canceled
        let src_dir = tempfile::tempdir().unwrap();
        let src_f = src_dir.path().join("src.bin");
        let dst_f = src_dir.path().join("dst.bin");
        fs::write(&src_f, &weight_bytes).unwrap();
        let pre_canceled = AtomicBool::new(true);
        let copy_err =
            copy_file_with_sha256(&src_f, &dst_f, weight_bytes.len() as u64, &pre_canceled)
                .unwrap_err();
        assert!(matches!(copy_err, ModelError::Canceled), "{copy_err:?}");
    }

    /// 重みファイル欠損・領収書サイズ不整合で `status()` が `Corrupt`、`acquire_inference_lease()` が拒否されること（H5）。
    #[test]
    fn missing_weights_rejects_inference_lease_and_marks_corrupt() {
        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");
        let mgr = Arc::new(MlModelManager::new(
            models_dir,
            Arc::new(NoopModelDownloader),
            Arc::new(FakeCompiler::ok()),
        ));
        install_fake_ready(&mgr, MlModelId::Lama);
        let path = mgr.resolve_installed(MlModelId::Lama).unwrap();
        // 初回リースは成功する
        let lease = mgr.acquire_inference_lease(MlModelId::Lama).unwrap();
        drop(lease);

        // weights/weight.bin を削除すると status()・acquire_inference_lease() ともに Corrupt 拒否
        fs::remove_file(path.join("LaMa512.mlmodelc/weights/weight.bin")).unwrap();
        assert!(matches!(
            mgr.status(MlModelId::Lama),
            MlModelStatus::Corrupt { .. }
        ));
        assert!(matches!(
            mgr.acquire_inference_lease(MlModelId::Lama),
            Err(ModelError::Corrupt(_))
        ));
    }

    /// 偽 `.mlmodelc` ローカル読込は拒否され、既存の正規 `Ready` 導入を壊さないこと（Gemini H4 / Codex H5）。
    #[test]
    fn unverified_mlmodelc_local_import_is_rejected_and_preserves_existing_ready() {
        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");
        let mgr = MlModelManager::new(
            models_dir,
            Arc::new(NoopModelDownloader),
            Arc::new(FakeCompiler::ok()),
        );
        let before = install_fake_ready(&mgr, MlModelId::Lama);

        // 任意の偽 LaMa512.mlmodelc フォルダをローカル読込に渡す
        let fake_src = tempfile::tempdir().unwrap();
        let fake_bundle = fake_src.path().join("LaMa512.mlmodelc");
        fs::create_dir_all(fake_bundle.join("weights")).unwrap();
        fs::write(fake_bundle.join("coremldata.bin"), b"evil").unwrap();
        fs::write(fake_bundle.join("model.mil"), b"evil").unwrap();
        fs::write(fake_bundle.join("weights/weight.bin"), b"evil").unwrap();

        let err = mgr.import_local(MlModelId::Lama, &fake_bundle).unwrap_err();
        assert!(matches!(err, ModelError::Invalid(_)), "{err:?}");
        // 既存の正規導入がそのまま保持されていること
        match mgr.status(MlModelId::Lama) {
            MlModelStatus::Ready {
                installed_at,
                size_bytes,
                ..
            } => {
                assert_eq!(installed_at, before.installed_at);
                assert_eq!(size_bytes, before.size_bytes);
            }
            other => panic!("existing install should remain Ready, got {other:?}"),
        }
        assert!(mgr.verify_installed_deep(MlModelId::Lama).is_ok());
    }

    /// 別マネージャ予約の拒否（Codex M4）と、他プロセスロック保持中に `.tmp-*` を消さないこと（Claude M10）。
    #[test]
    fn cross_manager_reservation_rejected_and_locked_models_dir_skips_cleanup() {
        let dir1 = tempfile::tempdir().unwrap();
        let dir2 = tempfile::tempdir().unwrap();
        let mgr1 = Arc::new(MlModelManager::new(
            dir1.path().join("models"),
            Arc::new(NoopModelDownloader),
            Arc::new(NoopModelCompiler),
        ));
        let mgr2 = Arc::new(MlModelManager::new(
            dir2.path().join("models"),
            Arc::new(NoopModelDownloader),
            Arc::new(NoopModelCompiler),
        ));

        let resv1 = mgr1.reserve_download(MlModelId::Lama).unwrap();
        assert!(matches!(
            mgr1.status(MlModelId::Lama),
            MlModelStatus::Downloading { .. }
        ));
        let err = mgr2.run_reserved_download(resv1, |_| {}).unwrap_err();
        assert!(matches!(err, ModelError::Invalid(_)), "{err:?}");
        // 拒否後、元の mgr1 の予約枠も Drop で確実に解放されていること
        assert_eq!(mgr1.status(MlModelId::Lama), MlModelStatus::NotInstalled);

        // 他プロセス相当の共有ロック保持中は cleanup_stale_staging が .tmp-* を消さない
        let models_dir = dir1.path().join("models");
        mgr1.ensure_models_dir().unwrap();
        let active_tmp = models_dir.join(".tmp-coreml-lama-1-otherproc-1");
        fs::create_dir_all(&active_tmp).unwrap();
        let held_shared = acquire_models_shared_lock_cancellable(
            &models_dir,
            &AtomicBool::new(false),
            MODELS_LOCK_MAX_WAIT,
            None,
        )
        .unwrap();
        assert_eq!(mgr1.cleanup_stale_staging(), 0);
        assert!(
            active_tmp.is_dir(),
            "他プロセス作業中の .tmp-* を消してはいけない"
        );
        drop(held_shared);

        // ロック解放後は掃除される
        assert_eq!(mgr1.cleanup_stale_staging(), 1);
        assert!(!active_tmp.exists());
    }

    /// `acquire_inference_lease` のディスク検証中も他モデルの `cancel()` がブロックされないこと（Gemini H3）。
    #[test]
    fn acquire_inference_lease_validation_does_not_block_other_model_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let (entered_tx, entered_rx) = mpsc::sync_channel(1);
        let (release_tx, release_rx) = mpsc::sync_channel(1);
        let release_guard = ReleaseGuard::new(release_tx);
        let entered_slot = Mutex::new(Some(entered_tx));
        let release_slot = Mutex::new(release_rx);

        let mut mgr_inner = MlModelManager::new(
            dir.path().join("models"),
            Arc::new(NoopModelDownloader),
            Arc::new(FakeCompiler::ok()),
        );
        mgr_inner.verify_hook = Some(Arc::new(move || {
            if let Some(tx) = entered_slot.lock().unwrap().take() {
                let _ = tx.send(());
            }
            let _ = release_slot.lock().unwrap().recv_timeout(TEST_SYNC_TIMEOUT);
        }));
        let mgr = Arc::new(mgr_inner);
        install_fake_ready(&mgr, MlModelId::Lama);

        // 別モデル（Sam2）の予約を張っておく
        let _sam_resv = mgr.reserve_download(MlModelId::Sam2).unwrap();

        let mgr_bg = Arc::clone(&mgr);
        let t = std::thread::spawn(move || mgr_bg.acquire_inference_lease(MlModelId::Lama));

        // Lama の acquire_inference_lease がロック外ディスク検証に入った状態で待つ
        entered_rx
            .recv_timeout(TEST_SYNC_TIMEOUT)
            .expect("worker did not reach verify_hook in time");
        // ManagerState ロックは解放済みなので Sam2 の cancel()・status() は即座に返る（デッドロックしない）
        assert!(mgr.cancel(MlModelId::Sam2));
        // 一方、Lama 自身の仮リースは保持中のため削除は Busy で拒否される
        assert!(matches!(
            mgr.delete(MlModelId::Lama),
            Err(ModelError::Busy(_))
        ));

        release_guard.release();
        let lease = t.join().unwrap().unwrap();
        drop(lease);
        // リース解放後は削除できる
        mgr.delete(MlModelId::Lama).unwrap();
    }

    /// `delete()` が壊れた（リンク先不在の）シンボリックリンクを見逃さず拒否すること（Gemini M4）。
    #[test]
    fn delete_rejects_broken_symlink_models_root() {
        let dir = tempfile::tempdir().unwrap();
        let dangling = dir.path().join("dangling_models");
        std::os::unix::fs::symlink(dir.path().join("nonexistent_target"), &dangling).unwrap();
        assert!(!dangling.exists());
        assert!(fs::symlink_metadata(&dangling).is_ok());

        let mgr = MlModelManager::new(
            dangling,
            Arc::new(NoopModelDownloader),
            Arc::new(NoopModelCompiler),
        );
        assert!(matches!(
            mgr.delete(MlModelId::Lama),
            Err(ModelError::Invalid(_))
        ));
    }

    /// `verify_installed_deep` が `PrecompiledMlModelC` の改ざんを検出し、
    /// `read_and_validate_receipt` が非 16 進 64 文字ダイジェストを拒否すること（Gemini M10）。
    #[test]
    fn deep_verify_catches_precompiled_tampering_and_non_hex_digest() {
        let (pre_m, cm_bytes, mil_bytes, w_bytes) = make_tiny_precompiled_manifest();
        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");
        let mut dl = FakeDownloader::default();
        dl.payloads
            .insert(pre_m.files[0].url.to_string(), cm_bytes.clone());
        dl.payloads
            .insert(pre_m.files[1].url.to_string(), mil_bytes.clone());
        dl.payloads
            .insert(pre_m.files[2].url.to_string(), w_bytes.clone());
        let mgr = MlModelManager::new(
            models_dir.clone(),
            Arc::new(dl),
            Arc::new(NoopModelCompiler),
        );
        mgr.execute_download_manifest_body(&pre_m, 1, &AtomicBool::new(false), &mut |_| {})
            .unwrap();
        let target = mgr.install_target_dir(&pre_m);
        assert!(read_and_validate_receipt(&models_dir, &target, &pre_m).is_ok());

        // 1. 非 16 進 64 文字の compiled_artifacts[0].sha256 は領収書検証で拒否される
        let receipt_path = target.join(RECEIPT_FILE);
        let orig_receipt_raw = fs::read(&receipt_path).unwrap();
        let mut forged: InstalledReceipt = serde_json::from_slice(&orig_receipt_raw).unwrap();
        forged.compiled_artifacts[0].sha256 = "z".repeat(64);
        fs::write(&receipt_path, serde_json::to_vec(&forged).unwrap()).unwrap();
        assert!(read_and_validate_receipt(&models_dir, &target, &pre_m).is_err());

        // 2. 元領収書に戻した上で、同長バイト改ざん＋領収書ハッシュまで偽装しても
        //    マニフェスト固定 SHA-256 照合で改ざんを検出する
        let mut tampered_w = w_bytes.clone();
        tampered_w[0] ^= 0xff;
        fs::write(target.join("pre.mlmodelc/weights/weight.bin"), &tampered_w).unwrap();
        let new_tree_hash =
            hash_directory_tree_cancellable(&target.join("pre.mlmodelc"), None).unwrap();
        let mut forged2: InstalledReceipt = serde_json::from_slice(&orig_receipt_raw).unwrap();
        forged2.compiled_artifacts[0].sha256 = new_tree_hash;
        fs::write(&receipt_path, serde_json::to_vec(&forged2).unwrap()).unwrap();
        // サイズは同じなので軽量 receipt チェックは通るが、verify_installed_deep のマニフェスト個別 SHA-256 照合で確実に失敗する
        assert!(read_and_validate_receipt(&models_dir, &target, &pre_m).is_ok());
        assert!(matches!(
            mgr.verify_installed_deep_manifest(&pre_m),
            Err(ModelError::Corrupt(_))
        ));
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
    fn full_download_and_verified_local_import_flow_works_for_both_formats() {
        let (tiny_pkg_manifest, manifest_bytes, weight_bytes) = make_tiny_pkg_manifest();
        let (pre_manifest, cm_bytes, mil_bytes, w_bytes) = make_tiny_precompiled_manifest();

        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");

        // 1. MlPackageCompile ダウンロード E2E
        let mut dl = FakeDownloader::default();
        dl.payloads.insert(
            tiny_pkg_manifest.files[0].url.to_string(),
            manifest_bytes.clone(),
        );
        dl.payloads.insert(
            tiny_pkg_manifest.files[1].url.to_string(),
            weight_bytes.clone(),
        );
        let mgr = MlModelManager::new(
            models_dir.clone(),
            Arc::new(dl),
            Arc::new(FakeCompiler::ok()),
        );
        let mut phases = Vec::new();
        let receipt = mgr
            .execute_download_manifest_body(
                &tiny_pkg_manifest,
                1,
                &AtomicBool::new(false),
                &mut |ev| phases.push(ev.phase),
            )
            .unwrap();
        assert_eq!(receipt.source, InstallSource::Download);
        assert!(phases.contains(&ModelProgressPhase::Downloading));
        assert!(phases.contains(&ModelProgressPhase::Verifying));
        assert!(phases.contains(&ModelProgressPhase::Compiling));
        let target = mgr.install_target_dir(&tiny_pkg_manifest);
        assert!(target.join("Tiny.mlmodelc/coremldata.bin").is_file());
        assert!(!target.join("Tiny.mlpackage").exists());
        assert_eq!(non_lock_entries(&models_dir), vec![MlModelId::Lama.slug()]);
        assert!(read_and_validate_receipt(&models_dir, &target, &tiny_pkg_manifest).is_ok());

        // 2. `.mlpackage` 厳密 SHA-256 ローカル読込（シンボリックリンク拒否含む）
        let local_src = tempfile::tempdir().unwrap();
        fs::create_dir_all(
            local_src
                .path()
                .join("Tiny.mlpackage/Data/com.apple.CoreML/weights"),
        )
        .unwrap();
        fs::write(
            local_src.path().join("Tiny.mlpackage/Manifest.json"),
            &manifest_bytes,
        )
        .unwrap();
        fs::write(
            local_src
                .path()
                .join("Tiny.mlpackage/Data/com.apple.CoreML/weights/weight.bin"),
            &weight_bytes,
        )
        .unwrap();
        let mut import_phases = Vec::new();
        let local_rec = mgr
            .import_local_manifest(
                &tiny_pkg_manifest,
                &local_src.path().join("Tiny.mlpackage"),
                |ev| import_phases.push(ev.phase),
            )
            .unwrap();
        assert_eq!(local_rec.source, InstallSource::LocalImport);
        assert!(import_phases.contains(&ModelProgressPhase::Verifying));
        assert!(import_phases.contains(&ModelProgressPhase::Compiling));
        assert_eq!(import_phases.last(), Some(&ModelProgressPhase::Completed));
        assert!(read_and_validate_receipt(&models_dir, &target, &tiny_pkg_manifest).is_ok());

        // シンボリックリンクにすり替えたファイルは拒否される
        fs::remove_file(local_src.path().join("Tiny.mlpackage/Manifest.json")).unwrap();
        let outside = local_src.path().join("outside.json");
        fs::write(&outside, &manifest_bytes).unwrap();
        std::os::unix::fs::symlink(
            &outside,
            local_src.path().join("Tiny.mlpackage/Manifest.json"),
        )
        .unwrap();
        let sym_err = mgr
            .import_local_manifest(
                &tiny_pkg_manifest,
                &local_src.path().join("Tiny.mlpackage"),
                |_| {},
            )
            .unwrap_err();
        assert!(matches!(sym_err, ModelError::Invalid(_)), "{sym_err:?}");

        // 3. PrecompiledMlModelC ダウンロード＆ローカル読込（NoopModelCompiler でも成功）
        let mut pre_dl = FakeDownloader::default();
        pre_dl
            .payloads
            .insert(pre_manifest.files[0].url.to_string(), cm_bytes);
        pre_dl
            .payloads
            .insert(pre_manifest.files[1].url.to_string(), mil_bytes);
        pre_dl
            .payloads
            .insert(pre_manifest.files[2].url.to_string(), w_bytes);
        let pre_mgr = MlModelManager::new(
            models_dir.clone(),
            Arc::new(pre_dl),
            Arc::new(NoopModelCompiler),
        );
        let pre_rec = pre_mgr
            .execute_download_manifest_body(&pre_manifest, 2, &AtomicBool::new(false), &mut |_| {})
            .unwrap();
        assert_eq!(pre_rec.source, InstallSource::Download);
        let pre_target = pre_mgr.install_target_dir(&pre_manifest);
        assert!(read_and_validate_receipt(&models_dir, &pre_target, &pre_manifest).is_ok());

        // 4. コンパイル失敗時はロールバックされ残骸 0
        let dir_fail = tempfile::tempdir().unwrap();
        let models_fail = dir_fail.path().join("models");
        let mut dl_fail = FakeDownloader::default();
        dl_fail
            .payloads
            .insert(tiny_pkg_manifest.files[0].url.to_string(), manifest_bytes);
        dl_fail
            .payloads
            .insert(tiny_pkg_manifest.files[1].url.to_string(), weight_bytes);
        let mgr_fail = MlModelManager::new(
            models_fail.clone(),
            Arc::new(dl_fail),
            Arc::new(FakeCompiler {
                fail: true,
                cancel_during: None,
            }),
        );
        let err = mgr_fail
            .execute_download_manifest_body(
                &tiny_pkg_manifest,
                3,
                &AtomicBool::new(false),
                &mut |_| {},
            )
            .unwrap_err();
        assert!(matches!(err, ModelError::CompileFailed(_)), "{err:?}");
        assert!(non_lock_entries(&models_fail).is_empty());
    }

    #[test]
    fn deep_verify_failure_persists_corrupt_status_until_reverified_or_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(MlModelManager::new(
            dir.path().join("models"),
            Arc::new(NoopModelDownloader),
            Arc::new(NoopModelCompiler),
        ));
        let receipt = install_fake_ready(&mgr, MlModelId::Lama);
        let m = manifest(MlModelId::Lama);
        assert!(matches!(
            mgr.status(MlModelId::Lama),
            MlModelStatus::Ready { .. }
        ));

        let weight = mgr
            .install_target_dir(m)
            .join(&receipt.compiled_artifacts[0].name)
            .join("weights/weight.bin");
        let original = fs::read(&weight).unwrap();
        fs::write(&weight, b"X").unwrap();

        let err = mgr.acquire_inference_lease(MlModelId::Lama).err().unwrap();
        assert!(matches!(err, ModelError::Corrupt(_)), "{err:?}");
        assert!(
            matches!(mgr.status(MlModelId::Lama), MlModelStatus::Corrupt { .. }),
            "深部検証失敗後は status() が Corrupt を維持すること"
        );
        // 2 回目のリース取得も即 Corrupt
        assert!(matches!(
            mgr.acquire_inference_lease(MlModelId::Lama).err(),
            Some(ModelError::Corrupt(_))
        ));

        // 復元＋再検証成功で Ready に戻る
        fs::write(&weight, &original).unwrap();
        mgr.verify_installed_deep(MlModelId::Lama).unwrap();
        assert!(matches!(
            mgr.status(MlModelId::Lama),
            MlModelStatus::Ready { .. }
        ));

        // 再破損 → verify_installed_deep 失敗で Corrupt 記憶 → 予約破棄や失敗した再導入では解除されない
        fs::write(&weight, b"Z").unwrap();
        assert!(matches!(
            mgr.verify_installed_deep(MlModelId::Lama),
            Err(ModelError::Corrupt(_))
        ));
        assert!(matches!(
            mgr.status(MlModelId::Lama),
            MlModelStatus::Corrupt { .. }
        ));
        drop(mgr.reserve_download(MlModelId::Lama).unwrap());
        assert!(
            matches!(mgr.status(MlModelId::Lama), MlModelStatus::Corrupt { .. }),
            "ダウンロード予約破棄後に Corrupt が誤解除されないこと"
        );
        let _ = mgr.import_local(MlModelId::Lama, dir.path());
        assert!(
            matches!(mgr.status(MlModelId::Lama), MlModelStatus::Corrupt { .. }),
            "失敗したローカル再導入後に Corrupt が誤解除されないこと"
        );
        mgr.delete(MlModelId::Lama).unwrap();
        assert!(matches!(
            mgr.status(MlModelId::Lama),
            MlModelStatus::NotInstalled
        ));
    }

    /// 1. 同一モデルのクロスプロセス同時導入拒否と導入完了後の一貫性・削除成功（PR #52 Codex P2 / ADR-296）。
    #[test]
    fn cross_process_same_model_install_blocks_concurrent_ops_and_finishes_cleanly() {
        let (tiny_m, manifest_bytes, weight_bytes) = make_tiny_pkg_manifest();
        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");

        let (start_tx, start_rx) = mpsc::sync_channel(1);
        let (release_tx, release_rx) = mpsc::sync_channel(1);
        let release_guard = ReleaseGuard::new(release_tx);
        let mut dl_a = FakeDownloader {
            on_start_tx: Some(Mutex::new(Some(start_tx))),
            on_release_rx: Some(Mutex::new(release_rx)),
            ..FakeDownloader::default()
        };
        dl_a.payloads
            .insert(tiny_m.files[0].url.to_string(), manifest_bytes);
        dl_a.payloads
            .insert(tiny_m.files[1].url.to_string(), weight_bytes);

        let mgr_a = Arc::new(MlModelManager::new(
            models_dir.clone(),
            Arc::new(dl_a),
            Arc::new(FakeCompiler::ok()),
        ));
        let mgr_b = Arc::new(MlModelManager::new(
            models_dir.clone(),
            Arc::new(NoopModelDownloader),
            Arc::new(FakeCompiler::ok()),
        ));

        let mgr_a_bg = Arc::clone(&mgr_a);
        let t = std::thread::spawn(move || {
            mgr_a_bg.execute_download_manifest_body(
                &tiny_m,
                10,
                &AtomicBool::new(false),
                &mut |_| {},
            )
        });

        // Manager A が ModelMutationLock（Level 1 SH + Level 2 EX）を保持してダウンロードに入ったことを確認
        start_rx
            .recv_timeout(TEST_SYNC_TIMEOUT)
            .expect("Manager A did not enter download_file in time");

        // Manager B からの同一モデル操作（delete / import_local / download / reserved download / inference lease / deep verify）はすべて即 Busy
        assert!(matches!(
            mgr_b.delete(MlModelId::Lama),
            Err(ModelError::Busy(_))
        ));
        assert!(matches!(
            mgr_b.import_local(MlModelId::Lama, dir.path()),
            Err(ModelError::Busy(_))
        ));
        let mut dl_phases = Vec::new();
        assert!(matches!(
            mgr_b.download(MlModelId::Lama, |ev| dl_phases.push(ev.phase)),
            Err(ModelError::Busy(_))
        ));
        assert_eq!(dl_phases, vec![ModelProgressPhase::Failed]);
        assert!(mgr_b.last_error(MlModelId::Lama).is_some());

        // reserve_download はプロセス内予約＋ディスク不作成を保ち、run_reserved_download でクロスプロセス Busy → Failed 終端を通知する
        let resv = mgr_b.reserve_download(MlModelId::Lama).unwrap();
        let mut resv_phases = Vec::new();
        assert!(matches!(
            mgr_b.run_reserved_download(resv, |ev| resv_phases.push(ev.phase)),
            Err(ModelError::Busy(_))
        ));
        assert_eq!(resv_phases, vec![ModelProgressPhase::Failed]);
        assert!(mgr_b.last_error(MlModelId::Lama).is_some());

        // <slug> 未作成でも既存ロックファイルの排他保持を検知して NotInstalled ではなく Busy を返す
        assert!(!models_dir.join(MlModelId::Lama.slug()).exists());
        assert!(matches!(
            mgr_b.acquire_inference_lease_cancellable(MlModelId::Lama, None),
            Err(ModelError::Busy(_))
        ));
        assert!(matches!(
            mgr_b.verify_installed_deep(MlModelId::Lama),
            Err(ModelError::Busy(_))
        ));

        // Manager A の導入を完了させる
        release_guard.release();
        let receipt = t.join().unwrap().unwrap();
        assert_eq!(receipt.source, InstallSource::Download);

        // 導入完了後は Manager B から整合検証・削除ともに正常成功し、ロックファイルは unlink されない
        mgr_b.verify_installed_deep_manifest(&tiny_m).unwrap();
        let target = mgr_b.install_target_dir(&tiny_m);
        assert!(read_and_validate_receipt(&models_dir, &target, &tiny_m).is_ok());

        mgr_b.delete(MlModelId::Lama).unwrap();
        assert!(non_lock_entries(&models_dir).is_empty());
        assert!(models_lock_path(&models_dir).is_file());
        assert!(model_lock_path(&models_dir, MlModelId::Lama).is_file());
    }

    /// 2. 既存導入済みモデルに対する変更ロックが別プロセスの delete/import/download から既存導入を保護すること。
    #[test]
    fn cross_process_mutation_lock_protects_existing_installation() {
        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");
        let (start_tx, start_rx) = mpsc::sync_channel(1);
        let (release_tx, release_rx) = mpsc::sync_channel(1);
        let release_guard = ReleaseGuard::new(release_tx);

        let mgr_a = Arc::new(MlModelManager::new(
            models_dir.clone(),
            Arc::new(FakeDownloader {
                on_start_tx: Some(Mutex::new(Some(start_tx))),
                on_release_rx: Some(Mutex::new(release_rx)),
                ..FakeDownloader::default()
            }),
            Arc::new(FakeCompiler::ok()),
        ));
        let mgr_b = Arc::new(MlModelManager::new(
            models_dir.clone(),
            Arc::new(NoopModelDownloader),
            Arc::new(FakeCompiler::ok()),
        ));

        let before = install_fake_ready(&mgr_a, MlModelId::Lama);
        mgr_b.verify_installed_deep(MlModelId::Lama).unwrap();

        // Manager A が既存 Lama の再ダウンロードを開始して Level 2 EX を保持する
        let mgr_a_bg = Arc::clone(&mgr_a);
        let t = std::thread::spawn(move || mgr_a_bg.download(MlModelId::Lama, |_| {}));
        start_rx
            .recv_timeout(TEST_SYNC_TIMEOUT)
            .expect("Manager A did not enter download_file in time");

        assert!(matches!(
            mgr_b.delete(MlModelId::Lama),
            Err(ModelError::Busy(_))
        ));
        assert!(matches!(
            mgr_b.import_local(MlModelId::Lama, dir.path()),
            Err(ModelError::Busy(_))
        ));
        assert!(matches!(
            mgr_b.download(MlModelId::Lama, |_| {}),
            Err(ModelError::Busy(_))
        ));
        assert!(matches!(
            mgr_b.acquire_inference_lease(MlModelId::Lama),
            Err(ModelError::Busy(_))
        ));
        assert!(matches!(
            mgr_b.verify_installed_deep(MlModelId::Lama),
            Err(ModelError::Busy(_))
        ));

        // Manager A をキャンセルして解放すると既存導入は 100% そのまま残っている
        assert!(mgr_a.cancel(MlModelId::Lama));
        release_guard.release();
        assert!(matches!(t.join().unwrap(), Err(ModelError::Canceled)));

        match mgr_b.status(MlModelId::Lama) {
            MlModelStatus::Ready {
                installed_at,
                size_bytes,
                ..
            } => {
                assert_eq!(installed_at, before.installed_at);
                assert_eq!(size_bytes, before.size_bytes);
            }
            other => panic!("existing install should remain intact, got {other:?}"),
        }
        mgr_b.verify_installed_deep(MlModelId::Lama).unwrap();
        let lease = mgr_b.acquire_inference_lease(MlModelId::Lama).unwrap();
        drop(lease);
    }

    /// 3. 別モデル同士の並列性：Manager A が Lama 導入中に Manager B が BiRefNet / Sam2 の導入・推論リース・削除をブロックなしで完遂できること。
    #[test]
    fn cross_process_different_models_operate_in_parallel_without_blocking() {
        let (tiny_lama, manifest_bytes, weight_bytes) = make_tiny_pkg_manifest();
        let (tiny_birefnet, cm_bytes, mil_bytes, w_bytes) = make_tiny_precompiled_manifest();

        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");

        // BiRefNet ローカルソースを用意
        let birefnet_src = tempfile::tempdir().unwrap();
        fs::create_dir_all(birefnet_src.path().join("pre.mlmodelc/weights")).unwrap();
        fs::write(
            birefnet_src.path().join("pre.mlmodelc/coremldata.bin"),
            &cm_bytes,
        )
        .unwrap();
        fs::write(
            birefnet_src.path().join("pre.mlmodelc/model.mil"),
            &mil_bytes,
        )
        .unwrap();
        fs::write(
            birefnet_src.path().join("pre.mlmodelc/weights/weight.bin"),
            &w_bytes,
        )
        .unwrap();

        let (start_tx, start_rx) = mpsc::sync_channel(1);
        let (release_tx, release_rx) = mpsc::sync_channel(1);
        let release_guard = ReleaseGuard::new(release_tx);
        let mut dl_a = FakeDownloader {
            on_start_tx: Some(Mutex::new(Some(start_tx))),
            on_release_rx: Some(Mutex::new(release_rx)),
            ..FakeDownloader::default()
        };
        dl_a.payloads
            .insert(tiny_lama.files[0].url.to_string(), manifest_bytes);
        dl_a.payloads
            .insert(tiny_lama.files[1].url.to_string(), weight_bytes);

        let mgr_a = Arc::new(MlModelManager::new(
            models_dir.clone(),
            Arc::new(dl_a),
            Arc::new(FakeCompiler::ok()),
        ));
        let mgr_b = Arc::new(MlModelManager::new(
            models_dir.clone(),
            Arc::new(NoopModelDownloader),
            Arc::new(FakeCompiler::ok()),
        ));

        // Sam2 を事前導入しておく（Lama 導入中の並列推論リース＆削除確認用）
        install_fake_ready(&mgr_b, MlModelId::Sam2);

        let mgr_a_bg = Arc::clone(&mgr_a);
        let t = std::thread::spawn(move || {
            mgr_a_bg.execute_download_manifest_body(
                &tiny_lama,
                1,
                &AtomicBool::new(false),
                &mut |_| {},
            )
        });
        start_rx
            .recv_timeout(TEST_SYNC_TIMEOUT)
            .expect("Manager A did not enter download_file in time");

        // Manager A が Lama の Level 1 SH + Level 2 EX(Lama) を保持したまま、
        // Manager B は BiRefNet のローカル導入・深部検証・削除、および Sam2 の推論リース・削除を即座に完遂できる
        let rec = mgr_b
            .import_local_manifest(&tiny_birefnet, birefnet_src.path(), |_| {})
            .unwrap();
        assert_eq!(rec.source, InstallSource::LocalImport);
        mgr_b
            .verify_installed_deep_manifest(&tiny_birefnet)
            .unwrap();
        mgr_b.delete(MlModelId::BiRefNet).unwrap();
        assert!(!models_dir.join(MlModelId::BiRefNet.slug()).exists());

        let sam_lease = mgr_b.acquire_inference_lease(MlModelId::Sam2).unwrap();
        assert_eq!(sam_lease.model_id(), MlModelId::Sam2);
        drop(sam_lease);
        mgr_b.delete(MlModelId::Sam2).unwrap();
        assert!(!models_dir.join(MlModelId::Sam2.slug()).exists());

        // Manager A の Lama 導入を完了させて整合検証
        release_guard.release();
        t.join().unwrap().unwrap();
        mgr_b.verify_installed_deep_manifest(&tiny_lama).unwrap();
    }

    /// 4. クロスプロセス `ModelInferenceLease` の共有・変更排他・掃除時モデル別スキップ・未存在時ディスク不作成・深部検証競合。
    #[test]
    fn cross_process_inference_lease_blocks_mutations_and_skips_only_leased_model_in_cleanup() {
        // 4a. models_dir 不在時は NotInstalled を返し、models_dir もロックファイルも作成しない
        let empty_dir = tempfile::tempdir().unwrap();
        let nonexistent_models = empty_dir.path().join("missing-models");
        let mgr_empty = Arc::new(MlModelManager::new(
            nonexistent_models.clone(),
            Arc::new(NoopModelDownloader),
            Arc::new(NoopModelCompiler),
        ));
        assert!(matches!(
            mgr_empty.acquire_inference_lease_cancellable(MlModelId::Lama, None),
            Err(ModelError::NotInstalled(_))
        ));
        assert!(!nonexistent_models.exists());
        assert!(matches!(
            mgr_empty.verify_installed_deep(MlModelId::Lama),
            Err(ModelError::NotInstalled(_))
        ));
        assert!(!nonexistent_models.exists());
        mgr_empty.delete(MlModelId::Lama).unwrap();
        assert!(!nonexistent_models.exists());

        // 4b. 共有推論リースと変更排他・cleanup_stale_staging のモデル別スキップ
        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");
        let mgr_a = Arc::new(MlModelManager::new(
            models_dir.clone(),
            Arc::new(NoopModelDownloader),
            Arc::new(FakeCompiler::ok()),
        ));
        let mgr_b = Arc::new(MlModelManager::new(
            models_dir.clone(),
            Arc::new(NoopModelDownloader),
            Arc::new(FakeCompiler::ok()),
        ));

        install_fake_ready(&mgr_a, MlModelId::Lama);
        mgr_a.install_fake_ready_for_test(MlModelId::BiRefNet);

        // models_dir は実在するが未導入の Sam2 に対してロックファイルを無駄に作らず NotInstalled を返す
        assert!(matches!(
            mgr_b.acquire_inference_lease_cancellable(MlModelId::Sam2, None),
            Err(ModelError::NotInstalled(_))
        ));
        assert!(!model_lock_path(&models_dir, MlModelId::Sam2).exists());

        // Manager A と Manager B が同時に Lama の ModelInferenceLease を取得できる（Level 2 SH 共存）
        let lease_a = mgr_a.acquire_inference_lease(MlModelId::Lama).unwrap();
        let lease_b = mgr_b.acquire_inference_lease(MlModelId::Lama).unwrap();
        assert!(mgr_b.verify_installed_deep(MlModelId::Lama).is_ok());

        // 両方保持中、および lease_a 解放後も lease_b 保持中は別マネージャからの変更がすべて Busy
        assert!(matches!(
            mgr_b.delete(MlModelId::Lama),
            Err(ModelError::Busy(_))
        ));
        drop(lease_a);
        assert!(matches!(
            mgr_a.delete(MlModelId::Lama),
            Err(ModelError::Busy(_))
        ));
        assert!(matches!(
            mgr_a.import_local(MlModelId::Lama, dir.path()),
            Err(ModelError::Busy(_))
        ));
        assert!(matches!(
            mgr_a.download(MlModelId::Lama, |_| {}),
            Err(ModelError::Busy(_))
        ));

        // リース中の Lama に残骸を置き、未リースの BiRefNet にはクラッシュ途中の .old-* と .tmp-*、ルートにも .tmp-* を置く
        let root_stale = models_dir.join(".tmp-stale-root-1");
        fs::create_dir_all(&root_stale).unwrap();

        let lama_slug = models_dir.join(MlModelId::Lama.slug());
        let lama_tmp = lama_slug.join(".tmp-lama-inner");
        let lama_old = lama_slug.join(".old-999-1");
        fs::create_dir_all(&lama_tmp).unwrap();
        fs::create_dir_all(&lama_old).unwrap();

        let birefnet_m = manifest(MlModelId::BiRefNet);
        let birefnet_slug = models_dir.join(MlModelId::BiRefNet.slug());
        let birefnet_target = mgr_a.install_target_dir(birefnet_m);
        let birefnet_old = birefnet_slug.join(".old-888-1");
        let birefnet_tmp = birefnet_slug.join(".tmp-birefnet-inner");
        fs::rename(&birefnet_target, &birefnet_old).unwrap();
        fs::create_dir_all(&birefnet_tmp).unwrap();

        // cleanup_stale_staging はルート .tmp-* と未リース BiRefNet を掃除・復元しつつ、リース中の Lama のみスキップする
        let cleaned = mgr_a.cleanup_stale_staging();
        assert_eq!(cleaned, 2);
        assert!(!root_stale.exists());
        assert!(
            lama_tmp.is_dir() && lama_old.is_dir(),
            "リース中モデル配下の残骸には一切触れないこと"
        );
        assert!(!birefnet_tmp.exists());
        assert!(
            birefnet_target.is_dir() && !birefnet_old.exists(),
            "未リースモデルの有効 .old-* は復元されること"
        );
        assert!(matches!(
            mgr_a.status(MlModelId::BiRefNet),
            MlModelStatus::Ready { .. }
        ));

        // Lama のリース解放後は Lama の残骸も正常に掃除される
        drop(lease_b);
        assert_eq!(mgr_a.cleanup_stale_staging(), 2);
        assert!(!lama_tmp.exists() && !lama_old.exists());

        // 他マネージャ相当が Level 2 EX を保持している間、verify_installed_deep は即 Busy を返す
        let held_excl = try_acquire_model_exclusive_lock(&models_dir, MlModelId::Lama).unwrap();
        assert!(matches!(
            mgr_b.verify_installed_deep(MlModelId::Lama),
            Err(ModelError::Busy(_))
        ));
        drop(held_excl);
        mgr_b.verify_installed_deep(MlModelId::Lama).unwrap();
    }

    /// 5. Level 1 排他ロック競合時に `download` / `import_local_with_progress` / `delete_with_progress` のすべてが
    ///    確実にポーリングループへ入った後で `cancel()` および `cancel_all()` へ即応し、`Canceled` 終端イベントを通知すること。
    #[test]
    fn level1_exclusive_contention_responds_promptly_to_cancel_and_times_out_to_busy() {
        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");
        let import_src = dir.path().join("import_src");
        fs::create_dir_all(&import_src).unwrap();

        let (wb_tx, wb_rx) = mpsc::channel::<MlModelId>();
        let mut mgr_inner = MlModelManager::new(
            models_dir.clone(),
            Arc::new(NoopModelDownloader),
            Arc::new(NoopModelCompiler),
        );
        mgr_inner.l1_would_block_hook = Some(Arc::new(move |id| {
            let _ = wb_tx.send(id);
        }));
        let mgr = Arc::new(mgr_inner);
        mgr.ensure_models_dir().unwrap();

        // 他プロセスの cleanup_stale_staging を模擬して Level 1 (.kura-models.lock) の排他ロックを保持
        let held_l1_excl = try_acquire_models_exclusive_lock(&models_dir).unwrap();

        let wait_all_entered_poll = |rx: &mpsc::Receiver<MlModelId>| {
            let mut seen = BTreeSet::new();
            let deadline = std::time::Instant::now() + TEST_SYNC_TIMEOUT;
            while seen.len() < 3 {
                let rem = deadline
                    .checked_duration_since(std::time::Instant::now())
                    .expect("workers did not enter Level 1 WouldBlock poll loop in time");
                let id = rx
                    .recv_timeout(rem)
                    .expect("workers did not enter Level 1 WouldBlock poll loop in time");
                seen.insert(id);
            }
            assert_eq!(
                seen,
                BTreeSet::from([MlModelId::Lama, MlModelId::Sam2, MlModelId::BiRefNet])
            );
        };

        // 5a. 個別 cancel() で download / import_local_with_progress / delete_with_progress の全 3 操作が即応すること
        let dl_phases = Arc::new(Mutex::new(Vec::new()));
        let imp_phases = Arc::new(Mutex::new(Vec::new()));
        let del_phases = Arc::new(Mutex::new(Vec::new()));

        let mgr_dl = Arc::clone(&mgr);
        let dl_phases_bg = Arc::clone(&dl_phases);
        let t_dl = std::thread::spawn(move || {
            mgr_dl.download(MlModelId::Lama, move |ev| {
                dl_phases_bg.lock().unwrap().push(ev.phase);
            })
        });

        let mgr_imp = Arc::clone(&mgr);
        let imp_src_bg = import_src.clone();
        let imp_phases_bg = Arc::clone(&imp_phases);
        let t_imp = std::thread::spawn(move || {
            mgr_imp.import_local_with_progress(MlModelId::Sam2, &imp_src_bg, move |ev| {
                imp_phases_bg.lock().unwrap().push(ev.phase);
            })
        });

        let mgr_del = Arc::clone(&mgr);
        let del_phases_bg = Arc::clone(&del_phases);
        let t_del = std::thread::spawn(move || {
            mgr_del.delete_with_progress(MlModelId::BiRefNet, move |ev| {
                del_phases_bg.lock().unwrap().push(ev.phase);
            })
        });

        wait_all_entered_poll(&wb_rx);

        let cancel_start = std::time::Instant::now();
        assert!(mgr.cancel(MlModelId::Lama));
        assert!(mgr.cancel(MlModelId::Sam2));
        assert!(mgr.cancel(MlModelId::BiRefNet));

        let dl_res = t_dl.join().unwrap();
        let imp_res = t_imp.join().unwrap();
        let del_res = t_del.join().unwrap();
        let cancel_elapsed = cancel_start.elapsed();

        assert!(
            cancel_elapsed < Duration::from_secs(1),
            "Level 1 ポーリング中の個別キャンセル応答が遅すぎます: {cancel_elapsed:?}"
        );
        assert!(matches!(dl_res, Err(ModelError::Canceled)), "{dl_res:?}");
        assert!(matches!(imp_res, Err(ModelError::Canceled)), "{imp_res:?}");
        assert!(matches!(del_res, Err(ModelError::Canceled)), "{del_res:?}");
        assert_eq!(
            dl_phases.lock().unwrap().as_slice(),
            &[ModelProgressPhase::Canceled]
        );
        assert_eq!(
            imp_phases.lock().unwrap().as_slice(),
            &[ModelProgressPhase::Canceled]
        );
        assert_eq!(
            del_phases.lock().unwrap().as_slice(),
            &[ModelProgressPhase::Canceled]
        );
        assert!(mgr.last_error(MlModelId::Lama).is_none());
        assert!(mgr.last_error(MlModelId::Sam2).is_none());
        assert!(mgr.last_error(MlModelId::BiRefNet).is_none());

        // 5b. cancel_all() でも全 3 操作がポーリング待機から即応して Canceled で終了すること
        let dl2_phases = Arc::new(Mutex::new(Vec::new()));
        let imp2_phases = Arc::new(Mutex::new(Vec::new()));
        let del2_phases = Arc::new(Mutex::new(Vec::new()));

        let mgr_dl2 = Arc::clone(&mgr);
        let dl2_bg = Arc::clone(&dl2_phases);
        let t_dl2 = std::thread::spawn(move || {
            mgr_dl2.download(MlModelId::Lama, move |ev| {
                dl2_bg.lock().unwrap().push(ev.phase);
            })
        });

        let mgr_imp2 = Arc::clone(&mgr);
        let imp2_bg = Arc::clone(&imp2_phases);
        let t_imp2 = std::thread::spawn(move || {
            mgr_imp2.import_local_with_progress(MlModelId::Sam2, &import_src, move |ev| {
                imp2_bg.lock().unwrap().push(ev.phase);
            })
        });

        let mgr_del2 = Arc::clone(&mgr);
        let del2_bg = Arc::clone(&del2_phases);
        let t_del2 = std::thread::spawn(move || {
            mgr_del2.delete_with_progress(MlModelId::BiRefNet, move |ev| {
                del2_bg.lock().unwrap().push(ev.phase);
            })
        });

        wait_all_entered_poll(&wb_rx);

        let cancel_all_start = std::time::Instant::now();
        mgr.cancel_all();
        assert!(matches!(t_dl2.join().unwrap(), Err(ModelError::Canceled)));
        assert!(matches!(t_imp2.join().unwrap(), Err(ModelError::Canceled)));
        assert!(matches!(t_del2.join().unwrap(), Err(ModelError::Canceled)));
        let cancel_all_elapsed = cancel_all_start.elapsed();
        assert!(
            cancel_all_elapsed < Duration::from_secs(1),
            "Level 1 ポーリング中の cancel_all 応答が遅すぎます: {cancel_all_elapsed:?}"
        );
        assert_eq!(
            dl2_phases.lock().unwrap().as_slice(),
            &[ModelProgressPhase::Canceled]
        );
        assert_eq!(
            imp2_phases.lock().unwrap().as_slice(),
            &[ModelProgressPhase::Canceled]
        );
        assert_eq!(
            del2_phases.lock().unwrap().as_slice(),
            &[ModelProgressPhase::Canceled]
        );
        assert!(mgr.last_error(MlModelId::Lama).is_none());
        assert!(mgr.last_error(MlModelId::Sam2).is_none());
        assert!(mgr.last_error(MlModelId::BiRefNet).is_none());

        // タイムアウト超過時は Busy で返ることも検証
        let timeout_err = ModelMutationLock::acquire_with_timeout(
            &models_dir,
            MlModelId::Sam2,
            &AtomicBool::new(false),
            Duration::from_millis(50),
        )
        .err()
        .unwrap();
        assert!(
            matches!(timeout_err, ModelError::Busy(_)),
            "{timeout_err:?}"
        );

        drop(held_l1_excl);
        // 解放後は即時取得できる
        let lock =
            ModelMutationLock::acquire(&models_dir, MlModelId::Sam2, &AtomicBool::new(false))
                .unwrap();
        drop(lock);
    }

    /// 6. ロックファイルのシンボリックリンク・FIFO・ディレクトリ・ソケット拒否（`O_NOFOLLOW | O_NONBLOCK`）と
    ///    `.kura-model-*.lock` 共存下でのクラッシュ復元。
    #[test]
    fn lock_files_reject_symlinks_fifos_and_dirs_and_preserve_crash_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");
        let mgr = Arc::new(MlModelManager::new(
            models_dir.clone(),
            Arc::new(NoopModelDownloader),
            Arc::new(NoopModelCompiler),
        ));
        mgr.ensure_models_dir().unwrap();
        let decoy = dir.path().join("decoy.txt");
        fs::write(&decoy, b"decoy").unwrap();

        let l1_lock = models_lock_path(&models_dir);
        let l2_lama = model_lock_path(&models_dir, MlModelId::Lama);

        // 6a. Level 2 シンボリックリンク（実在先・壊れたリンク両方）を全操作が Invalid 拒否
        std::os::unix::fs::symlink(&decoy, &l2_lama).unwrap();
        assert!(matches!(
            mgr.download(MlModelId::Lama, |_| {}),
            Err(ModelError::Invalid(_))
        ));
        assert!(matches!(
            mgr.import_local(MlModelId::Lama, dir.path()),
            Err(ModelError::Invalid(_))
        ));
        assert!(matches!(
            mgr.delete(MlModelId::Lama),
            Err(ModelError::Invalid(_))
        ));
        assert!(matches!(
            mgr.acquire_inference_lease(MlModelId::Lama),
            Err(ModelError::Invalid(_))
        ));
        assert!(matches!(
            mgr.verify_installed_deep(MlModelId::Lama),
            Err(ModelError::Invalid(_))
        ));
        fs::remove_file(&l2_lama).unwrap();

        std::os::unix::fs::symlink(dir.path().join("nonexistent-target"), &l2_lama).unwrap();
        assert!(matches!(
            mgr.delete(MlModelId::Lama),
            Err(ModelError::Invalid(_))
        ));
        assert!(matches!(
            mgr.acquire_inference_lease(MlModelId::Lama),
            Err(ModelError::Invalid(_))
        ));
        fs::remove_file(&l2_lama).unwrap();

        // 6b. Level 1 シンボリックリンク拒否（cleanup_stale_staging も追従せず 0 を返す）
        let _ = fs::remove_file(&l1_lock);
        std::os::unix::fs::symlink(&decoy, &l1_lock).unwrap();
        let stale_tmp = models_dir.join(".tmp-should-not-clean");
        fs::create_dir_all(&stale_tmp).unwrap();
        assert!(matches!(
            mgr.download(MlModelId::Sam2, |_| {}),
            Err(ModelError::Invalid(_))
        ));
        assert!(matches!(
            mgr.delete(MlModelId::Sam2),
            Err(ModelError::Invalid(_))
        ));
        assert_eq!(mgr.cleanup_stale_staging(), 0);
        assert!(stale_tmp.is_dir());
        fs::remove_file(&l1_lock).unwrap();
        fs::remove_dir(&stale_tmp).unwrap();

        // 6c. ディレクトリにすり替えたロックファイルを Invalid 拒否
        fs::create_dir(&l2_lama).unwrap();
        assert!(matches!(
            mgr.delete(MlModelId::Lama),
            Err(ModelError::Invalid(_))
        ));
        assert!(matches!(
            mgr.acquire_inference_lease(MlModelId::Lama),
            Err(ModelError::Invalid(_))
        ));
        fs::remove_dir(&l2_lama).unwrap();

        // 6d. Unix ドメインソケットにすり替えたロックファイルをブロックせず Invalid 拒否
        //     ($TMPDIR 長に依存せず macOS の sun_path 104 バイト上限に抵触しないよう /tmp 直下を使用)
        let sock_dir = tempfile::tempdir_in("/tmp").unwrap();
        let sock_models = sock_dir.path().join("m");
        let sock_mgr = Arc::new(MlModelManager::new(
            sock_models.clone(),
            Arc::new(NoopModelDownloader),
            Arc::new(NoopModelCompiler),
        ));
        sock_mgr.ensure_models_dir().unwrap();
        let sock_l2 = model_lock_path(&sock_models, MlModelId::Lama);
        let _sock = std::os::unix::net::UnixListener::bind(&sock_l2).unwrap();
        assert!(matches!(
            sock_mgr.delete(MlModelId::Lama),
            Err(ModelError::Invalid(_))
        ));
        assert!(matches!(
            sock_mgr.acquire_inference_lease(MlModelId::Lama),
            Err(ModelError::Invalid(_))
        ));
        drop(_sock);
        fs::remove_file(&sock_l2).unwrap();

        // 6e. FIFO（名前付きパイプ）を O_NONBLOCK でブロックせず即座に Invalid 拒否（Level 1 / Level 2 双方）
        let mkfifo_status = std::process::Command::new("mkfifo")
            .arg(&l2_lama)
            .status()
            .unwrap();
        assert!(mkfifo_status.success());
        assert!(matches!(
            mgr.delete(MlModelId::Lama),
            Err(ModelError::Invalid(_))
        ));
        assert!(matches!(
            mgr.acquire_inference_lease(MlModelId::Lama),
            Err(ModelError::Invalid(_))
        ));
        assert!(matches!(
            mgr.verify_installed_deep(MlModelId::Lama),
            Err(ModelError::Invalid(_))
        ));
        fs::remove_file(&l2_lama).unwrap();

        let _ = fs::remove_file(&l1_lock);
        let mkfifo_l1 = std::process::Command::new("mkfifo")
            .arg(&l1_lock)
            .status()
            .unwrap();
        assert!(mkfifo_l1.success());
        assert!(matches!(
            mgr.download(MlModelId::Sam2, |_| {}),
            Err(ModelError::Invalid(_))
        ));
        assert_eq!(mgr.cleanup_stale_staging(), 0);
        fs::remove_file(&l1_lock).unwrap();

        // 6f. .kura-models.lock と .kura-model-*.lock が共存した状態で .old-* 復元＋.tmp-* 掃除が正常動作し、
        //     両ロックファイルは unlink されないこと
        install_fake_ready(&mgr, MlModelId::Lama);
        let lease = mgr.acquire_inference_lease(MlModelId::Lama).unwrap();
        drop(lease);
        assert!(l2_lama.is_file());

        let m = manifest(MlModelId::Lama);
        let target = mgr.install_target_dir(m);
        let slug_dir = models_dir.join(MlModelId::Lama.slug());
        let old_backup = slug_dir.join(".old-55555-1");
        let root_tmp = models_dir.join(".tmp-coreml-lama-1-55555-1");
        let slug_tmp = slug_dir.join(".tmp-inner-55555-2");
        fs::rename(&target, &old_backup).unwrap();
        fs::create_dir_all(&root_tmp).unwrap();
        fs::create_dir_all(&slug_tmp).unwrap();

        let cleaned = mgr.cleanup_stale_staging();
        assert_eq!(cleaned, 2);
        assert!(target.is_dir() && !old_backup.exists());
        assert!(!root_tmp.exists() && !slug_tmp.exists());
        assert!(matches!(
            mgr.status(MlModelId::Lama),
            MlModelStatus::Ready { .. }
        ));
        mgr.verify_installed_deep(MlModelId::Lama).unwrap();
        assert!(l1_lock.is_file());
        assert!(l2_lama.is_file());

        // 6g. models_dir 自体がシンボリックリンクのときはロックファイルを開く前に Invalid 拒否（cleanup は 0）
        let link_models = dir.path().join("symlink-models");
        std::os::unix::fs::symlink(&models_dir, &link_models).unwrap();
        let link_mgr = Arc::new(MlModelManager::new(
            link_models,
            Arc::new(NoopModelDownloader),
            Arc::new(NoopModelCompiler),
        ));
        assert!(matches!(
            link_mgr.acquire_inference_lease(MlModelId::Lama),
            Err(ModelError::Invalid(_))
        ));
        assert!(matches!(
            link_mgr.verify_installed_deep(MlModelId::Lama),
            Err(ModelError::Invalid(_))
        ));
        assert!(matches!(
            link_mgr.download(MlModelId::Lama, |_| {}),
            Err(ModelError::Invalid(_))
        ));
        assert!(matches!(
            link_mgr.delete(MlModelId::Lama),
            Err(ModelError::Invalid(_))
        ));
        assert_eq!(link_mgr.cleanup_stale_staging(), 0);
    }

    /// 7. `<slug>` が非ディレクトリ（通常ファイル・シンボリックリンク）かつ既存ロック不在のとき、
    ///    ロックファイルを作らずに即時 `ModelError::Corrupt`（`status()` は `Corrupt`）を返すこと（PR #60 項目 1）。
    #[test]
    fn non_dir_slug_without_lock_file_returns_corrupt_without_creating_lock() {
        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");
        let mgr = Arc::new(MlModelManager::new(
            models_dir.clone(),
            Arc::new(NoopModelDownloader),
            Arc::new(NoopModelCompiler),
        ));
        mgr.ensure_models_dir().unwrap();

        // 通常ファイルで置き換えた <slug>（ロックファイル未作成）
        let lama_slug = models_dir.join(MlModelId::Lama.slug());
        fs::write(&lama_slug, b"not-a-directory").unwrap();
        assert!(matches!(
            mgr.acquire_inference_lease_cancellable(MlModelId::Lama, None),
            Err(ModelError::Corrupt(_))
        ));
        assert!(matches!(
            mgr.verify_installed_deep(MlModelId::Lama),
            Err(ModelError::Corrupt(_))
        ));
        assert!(matches!(
            mgr.status(MlModelId::Lama),
            MlModelStatus::Corrupt { .. }
        ));
        assert!(
            !model_lock_path(&models_dir, MlModelId::Lama).exists(),
            "非ディレクトリ <slug> の破損検知でロックファイルを作成してはならない"
        );

        // シンボリックリンクで置き換えた <slug>（ロックファイル未作成）
        let decoy = dir.path().join("decoy_dir");
        fs::create_dir_all(&decoy).unwrap();
        let sam_slug = models_dir.join(MlModelId::Sam2.slug());
        std::os::unix::fs::symlink(&decoy, &sam_slug).unwrap();
        assert!(matches!(
            mgr.acquire_inference_lease_cancellable(MlModelId::Sam2, None),
            Err(ModelError::Corrupt(_))
        ));
        assert!(matches!(
            mgr.verify_installed_deep(MlModelId::Sam2),
            Err(ModelError::Corrupt(_))
        ));
        assert!(matches!(
            mgr.status(MlModelId::Sam2),
            MlModelStatus::Corrupt { .. }
        ));
        assert!(!model_lock_path(&models_dir, MlModelId::Sam2).exists());
    }

    /// 8. OS 別 `is_flock_unsupported` が `ENOLCK` 等を絶対に呑み込まず、真の非対応 errno のみ受理すること（PR #60 項目 2）。
    #[test]
    fn is_flock_unsupported_excludes_enolck_and_accepts_platform_unsupported_errnos() {
        assert!(is_flock_unsupported(&std::io::Error::from(
            std::io::ErrorKind::Unsupported
        )));
        assert!(!is_flock_unsupported(&std::io::Error::from(
            std::io::ErrorKind::PermissionDenied
        )));

        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        ))]
        {
            for code in [45, 78, 102] {
                assert!(
                    is_flock_unsupported(&std::io::Error::from_raw_os_error(code)),
                    "BSD/macOS unsupported errno {code} should return true"
                );
            }
            for code in [37, 77, 95, 5, 13] {
                assert!(
                    !is_flock_unsupported(&std::io::Error::from_raw_os_error(code)),
                    "BSD/macOS errno {code} (including ENOLCK=77) must NEVER be treated as unsupported"
                );
            }
        }

        #[cfg(target_os = "linux")]
        {
            for code in [38, 95] {
                assert!(
                    is_flock_unsupported(&std::io::Error::from_raw_os_error(code)),
                    "Linux unsupported errno {code} should return true"
                );
            }
            for code in [37, 45, 77, 102, 5, 13] {
                assert!(
                    !is_flock_unsupported(&std::io::Error::from_raw_os_error(code)),
                    "Linux errno {code} (including ENOLCK=37) must NEVER be treated as unsupported"
                );
            }
        }
    }

    /// 9. 開放／`flock` 後の `(dev, ino)` および `models_dir` 再検証が差し替え TOCTOU を `Invalid` で拒否すること（PR #60 項目 4）。
    #[test]
    fn verify_lock_file_identity_rejects_swapped_lock_file_and_models_dir() {
        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");
        fs::create_dir_all(&models_dir).unwrap();
        let lock_path = model_lock_path(&models_dir, MlModelId::Lama);

        let file = open_regular_lock_file_create(&models_dir, &lock_path).unwrap();
        assert!(verify_lock_file_identity(&models_dir, &file, &lock_path).is_ok());

        // 1. lock_path を別 inode の通常ファイルへ差し替えた場合 -> Invalid
        fs::remove_file(&lock_path).unwrap();
        fs::write(&lock_path, b"swapped").unwrap();
        assert!(matches!(
            verify_lock_file_identity(&models_dir, &file, &lock_path),
            Err(ModelError::Invalid(_))
        ));

        // 2. lock_path をシンボリックリンクへ差し替えた場合 -> Invalid
        let decoy = dir.path().join("decoy.lock");
        fs::write(&decoy, b"decoy").unwrap();
        fs::remove_file(&lock_path).unwrap();
        std::os::unix::fs::symlink(&decoy, &lock_path).unwrap();
        assert!(matches!(
            verify_lock_file_identity(&models_dir, &file, &lock_path),
            Err(ModelError::Invalid(_))
        ));

        // 3. lock_path をディレクトリへ差し替えた場合 -> Invalid
        fs::remove_file(&lock_path).unwrap();
        fs::create_dir(&lock_path).unwrap();
        assert!(matches!(
            verify_lock_file_identity(&models_dir, &file, &lock_path),
            Err(ModelError::Invalid(_))
        ));

        // 4. models_dir がシンボリックリンクへ差し替わった場合 -> Invalid
        let sym_models = dir.path().join("sym_models");
        std::os::unix::fs::symlink(&models_dir, &sym_models).unwrap();
        assert!(matches!(
            verify_lock_file_identity(&sym_models, &file, &lock_path),
            Err(ModelError::Invalid(_))
        ));
    }

    /// 10. `cleanup_stale_staging` の Level 1 SH フォールバック（他モデル変更中でも未競合モデルの `.old-*` を復元しつつ
    ///     ルート `.tmp-*` には触れない）と、健全導入済みモデルへの不要な Level 2 EX 回避（PR #60 項目 5）。
    #[test]
    fn cleanup_stale_staging_restores_uncontested_model_via_level1_sh_fallback_and_skips_clean_models()
     {
        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");
        let mgr_a = Arc::new(MlModelManager::new(
            models_dir.clone(),
            Arc::new(NoopModelDownloader),
            Arc::new(FakeCompiler::ok()),
        ));
        let mgr_b = Arc::new(MlModelManager::new(
            models_dir.clone(),
            Arc::new(NoopModelDownloader),
            Arc::new(FakeCompiler::ok()),
        ));

        // Lama: target -> .old-*（置換途中クラッシュ状態）＋ 内部 .tmp-*
        install_fake_ready(&mgr_a, MlModelId::Lama);
        let lama_m = manifest(MlModelId::Lama);
        let lama_slug = models_dir.join(MlModelId::Lama.slug());
        let lama_target = mgr_a.install_target_dir(lama_m);
        let lama_old = lama_slug.join(".old-4242-1");
        let lama_tmp = lama_slug.join(".tmp-4242-2");
        fs::rename(&lama_target, &lama_old).unwrap();
        fs::create_dir_all(&lama_tmp).unwrap();

        // Sam2: 健全な導入済みモデル（.tmp-* / .old-* なし・ロックファイル未作成）
        install_fake_ready(&mgr_a, MlModelId::Sam2);
        assert!(!model_lock_path(&models_dir, MlModelId::Sam2).exists());

        // ルートに BiRefNet 用の進行中 .tmp-* を置き、他プロセス相当が BiRefNet の変更ロック（Level 1 SH + Level 2 EX）を保持
        let biref_root_tmp = models_dir.join(".tmp-coreml-birefnet-1-active-1");
        fs::create_dir_all(&biref_root_tmp).unwrap();
        let biref_mutation_lock =
            ModelMutationLock::acquire(&models_dir, MlModelId::BiRefNet, &AtomicBool::new(false))
                .unwrap();

        // Level 1 EX は Busy だが Level 1 SH フォールバックにより:
        // - ルート .tmp-* は BiRefNet 作業中のため絶対に消さない
        // - 未競合 Lama の .old-* は復元され、内部 .tmp-* は掃除される
        // - 健全な Sam2 は事前 peek でスキップされ Level 2 EX ロック自体を取得しない（ロックファイル不作成＆推論リース非競合）
        let cleaned = mgr_b.cleanup_stale_staging();
        assert_eq!(cleaned, 1);
        assert!(
            biref_root_tmp.is_dir(),
            "Level 1 SH フォールバック中はルート .tmp-* を消してはいけない"
        );
        assert!(
            lama_target.is_dir() && !lama_old.exists() && !lama_tmp.exists(),
            "他モデル変更中でも未競合モデルの .old-* は復元されること"
        );
        assert!(matches!(
            mgr_b.status(MlModelId::Lama),
            MlModelStatus::Ready { .. }
        ));
        assert!(
            !model_lock_path(&models_dir, MlModelId::Sam2).exists(),
            "健全モデルに対して不要な Level 2 EX ロックを取らないこと"
        );

        // 健全モデルの推論リース取得中も cleanup_stale_staging と競合せず正常完了する
        let sam_lease = mgr_b.acquire_inference_lease(MlModelId::Sam2).unwrap();
        drop(biref_mutation_lock);
        assert_eq!(mgr_b.cleanup_stale_staging(), 1);
        assert!(!biref_root_tmp.exists());
        assert!(matches!(
            mgr_b.status(MlModelId::Sam2),
            MlModelStatus::Ready { .. }
        ));
        drop(sam_lease);
    }

    /// 11. `verified_generations` が一時 `Busy` で無意味に消去されず、`verify_installed_deep` の破損検知時は確実に無効化されること（PR #60 項目 5）。
    #[test]
    fn verified_generations_survives_busy_and_clears_on_deep_verify_corrupt() {
        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");
        let mgr = Arc::new(MlModelManager::new(
            models_dir.clone(),
            Arc::new(NoopModelDownloader),
            Arc::new(FakeCompiler::ok()),
        ));
        let receipt = install_fake_ready(&mgr, MlModelId::Lama);

        // 初回リースで verified_generations を温める
        let lease = mgr.acquire_inference_lease(MlModelId::Lama).unwrap();
        drop(lease);
        assert!(
            mgr.lock_state()
                .verified_generations
                .contains_key(&MlModelId::Lama)
        );

        // 別プロセス相当の Level 2 EX による一時 Busy で verified_generations を捨てない
        let held_excl = try_acquire_model_exclusive_lock(&models_dir, MlModelId::Lama).unwrap();
        assert!(matches!(
            mgr.acquire_inference_lease(MlModelId::Lama),
            Err(ModelError::Busy(_))
        ));
        assert!(
            mgr.lock_state()
                .verified_generations
                .contains_key(&MlModelId::Lama),
            "一時 Busy で verified_generations を破棄してはならない"
        );
        drop(held_excl);

        // 重み改ざん後の verify_installed_deep 失敗で verified_generations が確実に消去され、
        // 後続 acquire_inference_lease が古いキャッシュをすり抜けないこと
        let m = manifest(MlModelId::Lama);
        let weight = mgr
            .install_target_dir(m)
            .join(&receipt.compiled_artifacts[0].name)
            .join("weights/weight.bin");
        fs::write(&weight, b"X").unwrap();
        assert!(matches!(
            mgr.verify_installed_deep(MlModelId::Lama),
            Err(ModelError::Corrupt(_))
        ));
        assert!(
            !mgr.lock_state()
                .verified_generations
                .contains_key(&MlModelId::Lama)
        );
        assert!(matches!(
            mgr.acquire_inference_lease(MlModelId::Lama),
            Err(ModelError::Corrupt(_))
        ));
    }

    /// 12. `status()` が非作成 Level 2 共有ロックで保護され、別プロセスの置換途中ギャップで一過性 `Corrupt`/`NotInstalled` を返さないこと（PR #60 項目 6）。
    #[test]
    fn status_uses_non_creating_shared_lock_and_avoids_transient_corrupt_during_swap() {
        // 12a. 未作成 models_dir・未導入モデルで一切ディスク作成しない
        let empty_dir = tempfile::tempdir().unwrap();
        let missing_models = empty_dir.path().join("missing-models");
        let mgr_empty = MlModelManager::new(
            missing_models.clone(),
            Arc::new(NoopModelDownloader),
            Arc::new(NoopModelCompiler),
        );
        assert_eq!(
            mgr_empty.status(MlModelId::Lama),
            MlModelStatus::NotInstalled
        );
        assert!(!missing_models.exists());

        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");
        let mgr_a = MlModelManager::new(
            models_dir.clone(),
            Arc::new(NoopModelDownloader),
            Arc::new(FakeCompiler::ok()),
        );
        let mgr_b = MlModelManager::new(
            models_dir.clone(),
            Arc::new(NoopModelDownloader),
            Arc::new(FakeCompiler::ok()),
        );

        install_fake_ready(&mgr_a, MlModelId::Lama);
        assert_eq!(mgr_b.status(MlModelId::Sam2), MlModelStatus::NotInstalled);
        assert!(
            !model_lock_path(&models_dir, MlModelId::Sam2).exists(),
            "未導入モデルへの status() でロックファイルを作成してはならない"
        );

        // 12b. 別プロセスが Level 2 EX を保持して target -> .old-* へ移動した置換ギャップ中でも、
        //      mgr_b.status() は Corrupt/NotInstalled/Compiling を返さず専用 Busy 状態で安全に報告する
        let held_excl = try_acquire_model_exclusive_lock(&models_dir, MlModelId::Lama).unwrap();
        let m = manifest(MlModelId::Lama);
        let target = mgr_a.install_target_dir(m);
        let old = models_dir.join(MlModelId::Lama.slug()).join(".old-swap-1");
        fs::rename(&target, &old).unwrap();

        assert_eq!(
            mgr_b.status(MlModelId::Lama),
            MlModelStatus::Busy {
                reason: "別プロセスで処理中…".into()
            }
        );
        let resolve_err = mgr_b.resolve_installed(MlModelId::Lama).unwrap_err();
        assert!(
            matches!(&resolve_err, ModelError::Busy(msg) if msg.contains("別プロセスで処理中です") && !msg.contains("導入処理中")),
            "{resolve_err:?}"
        );

        // 置換完了後に Level 2 EX を解放すれば即 Ready に戻る
        fs::rename(&old, &target).unwrap();
        drop(held_excl);
        assert!(matches!(
            mgr_b.status(MlModelId::Lama),
            MlModelStatus::Ready { .. }
        ));
    }

    /// 13. `ModelError::Canceled` の表示文言が全操作（ダウンロード／ローカル読込／削除）に対し中立であること（PR #60 項目 7）。
    #[test]
    fn canceled_error_display_is_action_neutral() {
        assert_eq!(
            ModelError::Canceled.to_string(),
            "AI モデルの操作を中止しました"
        );
    }

    /// 14. 既存 Level 2 ロックファイルが読み取り専用（`0400`）でも `O_RDONLY` 優先オープンにより
    ///     `status()`・`verify_installed_deep()`・`acquire_inference_lease()` の共有ロックが成功すること（PR #60 Pass 2 Low #2）。
    #[test]
    fn read_only_model_lock_file_allows_shared_read_locks() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");
        let mgr = Arc::new(MlModelManager::new(
            models_dir.clone(),
            Arc::new(NoopModelDownloader),
            Arc::new(FakeCompiler::ok()),
        ));
        install_fake_ready(&mgr, MlModelId::Lama);

        let lock_path = model_lock_path(&models_dir, MlModelId::Lama);
        let init_lease = mgr.acquire_inference_lease(MlModelId::Lama).unwrap();
        drop(init_lease);
        assert!(lock_path.is_file());

        fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o400)).unwrap();

        let status = mgr.status(MlModelId::Lama);
        let deep = mgr.verify_installed_deep(MlModelId::Lama);
        let lease = mgr.acquire_inference_lease(MlModelId::Lama);

        // テスト終了時の片付けを確実にするため権限を戻す
        let _ = fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o600));

        assert!(matches!(status, MlModelStatus::Ready { .. }), "{status:?}");
        assert!(deep.is_ok(), "{deep:?}");
        assert!(lease.is_ok(), "{:?}", lease.err());
    }

    /// 15. 空の `<slug>` ディレクトリ（`target` 欠損かつ `.tmp-*`/`.old-*` ゼロ）に対して
    ///     `cleanup_stale_staging()` が不要な Level 2 排他ロック取得・ロックファイル作成を行わないこと（PR #60 Pass 2 Low #3）。
    #[test]
    fn cleanup_stale_staging_skips_empty_slug_dir_without_creating_model_lock() {
        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");
        let mgr = MlModelManager::new(
            models_dir.clone(),
            Arc::new(NoopModelDownloader),
            Arc::new(NoopModelCompiler),
        );
        mgr.ensure_models_dir().unwrap();

        let empty_slug = models_dir.join(MlModelId::Lama.slug());
        fs::create_dir_all(&empty_slug).unwrap();
        assert!(!slug_needs_staging_cleanup(&empty_slug));

        assert_eq!(mgr.cleanup_stale_staging(), 0);
        assert!(
            !model_lock_path(&models_dir, MlModelId::Lama).exists(),
            ".tmp-*/.old-* が無い空 <slug> に対して不要なモデル別ロックファイルを作成してはならない"
        );
    }

    /// 16. `verify_installed_deep_manifest_mon` が `Invalid`・`Io` エラー時も `verified_generations` を消去し、
    ///     `Canceled` 時は保持すること（PR #60 Pass 2 Low #4）。
    #[test]
    fn deep_verify_clears_verified_generations_on_invalid_and_io_but_keeps_on_canceled() {
        use std::os::unix::fs::PermissionsExt;

        struct AlwaysCanceledMonitor;
        impl kura_engine::Monitor for AlwaysCanceledMonitor {
            fn canceled(&self) -> bool {
                true
            }
            fn progress(&self, _done: u64, _total: u64) {}
        }

        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");
        let mgr = Arc::new(MlModelManager::new(
            models_dir.clone(),
            Arc::new(NoopModelDownloader),
            Arc::new(FakeCompiler::ok()),
        ));
        let receipt = install_fake_ready(&mgr, MlModelId::Lama);

        // 1. Canceled では verified_generations を保持する
        let lease = mgr.acquire_inference_lease(MlModelId::Lama).unwrap();
        drop(lease);
        assert!(
            mgr.lock_state()
                .verified_generations
                .contains_key(&MlModelId::Lama)
        );
        let canceled_err = mgr
            .verify_installed_deep_manifest_mon(
                manifest(MlModelId::Lama),
                Some(&AlwaysCanceledMonitor),
            )
            .unwrap_err();
        assert!(matches!(canceled_err, ModelError::Canceled));
        assert!(
            mgr.lock_state()
                .verified_generations
                .contains_key(&MlModelId::Lama),
            "Canceled で verified_generations を破棄してはならない"
        );

        // 2. Invalid エラー時に verified_generations を確実に消去する
        const BAD_BUNDLE_NAME: &str = "bad\\bundle.mlmodelc";
        const INVALID_BUNDLES: &[super::super::manifest::CompiledBundleSpec] =
            &[super::super::manifest::CompiledBundleSpec {
                source_mlpackage: None,
                compiled_name: BAD_BUNDLE_NAME,
                compute_units: "cpu_and_gpu",
            }];
        let invalid_manifest = ModelManifest {
            id: MlModelId::Lama,
            display_name: "Invalid Test",
            summary: "",
            license: "MIT",
            license_notice: None,
            upstream_repo: "https://example.com",
            commit_sha: "0000000000000000000000000000000000000000",
            format: ModelPackageFormat::MlPackageCompile,
            estimated_disk_bytes: 1,
            files: &[],
            bundles: INVALID_BUNDLES,
        };
        let invalid_target = mgr.install_target_dir(&invalid_manifest);
        let invalid_bundle = invalid_target.join(BAD_BUNDLE_NAME);
        fs::create_dir_all(invalid_bundle.join("weights")).unwrap();
        fs::write(invalid_bundle.join("coremldata.bin"), b"c").unwrap();
        fs::write(invalid_bundle.join("model.mil"), b"m").unwrap();
        fs::write(invalid_bundle.join("weights/weight.bin"), b"w").unwrap();
        let invalid_size = dir_tree_size(&invalid_bundle).unwrap();
        let invalid_receipt = InstalledReceipt {
            model_id: MlModelId::Lama.id().to_string(),
            manifest_digest: invalid_manifest.manifest_digest(),
            installed_at: 1,
            size_bytes: invalid_size,
            source: InstallSource::LocalImport,
            compiled_artifacts: vec![CompiledArtifactReceipt {
                name: BAD_BUNDLE_NAME.to_string(),
                sha256: "0".repeat(64),
            }],
        };
        fs::write(
            invalid_target.join(RECEIPT_FILE),
            serde_json::to_vec(&invalid_receipt).unwrap(),
        )
        .unwrap();
        let invalid_err = mgr
            .verify_installed_deep_manifest_mon(&invalid_manifest, None)
            .unwrap_err();
        assert!(
            matches!(invalid_err, ModelError::Invalid(_)),
            "{invalid_err:?}"
        );
        assert!(
            !mgr.lock_state()
                .verified_generations
                .contains_key(&MlModelId::Lama),
            "Invalid エラー時に verified_generations を消去すること"
        );
        let _ = remove_path_no_follow(&invalid_target);

        // 3. Io エラー時（0000 権限で読取不可）にも verified_generations を消去する
        let lease2 = mgr.acquire_inference_lease(MlModelId::Lama).unwrap();
        drop(lease2);
        assert!(
            mgr.lock_state()
                .verified_generations
                .contains_key(&MlModelId::Lama)
        );
        let weight = mgr
            .install_target_dir(manifest(MlModelId::Lama))
            .join(&receipt.compiled_artifacts[0].name)
            .join("weights/weight.bin");
        fs::set_permissions(&weight, fs::Permissions::from_mode(0o000)).unwrap();
        let io_err = mgr
            .verify_installed_deep_manifest_mon(manifest(MlModelId::Lama), None)
            .unwrap_err();
        let _ = fs::set_permissions(&weight, fs::Permissions::from_mode(0o600));
        assert!(matches!(io_err, ModelError::Io(_)), "{io_err:?}");
        assert!(
            !mgr.lock_state()
                .verified_generations
                .contains_key(&MlModelId::Lama),
            "Io エラー時に verified_generations を消去すること"
        );
    }
}
