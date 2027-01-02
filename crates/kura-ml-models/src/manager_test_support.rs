//! `ml_models` 単体テスト共通フィクスチャ・フェイク実装。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use std::collections::HashMap;
use std::sync::mpsc;
use std::time::Duration;

use super::fs_ops::{dir_tree_size, now_ms_utc, remove_path_no_follow};
use super::locks::{MODEL_LOCK_PREFIX, MODEL_LOCK_SUFFIX, MODELS_LOCK_FILE};
use super::manager::MlModelManager;
use super::manifest::{
    CompiledBundleSpec, MlModelId, ModelFileSpec, ModelManifest, ModelPackageFormat, manifest,
};
use super::receipt::RECEIPT_FILE;
use super::sha256::sha256_hex;
use super::transport::{DownloadResult, ModelCompiler, ModelDownloader, ModelError};
use super::types::{CompiledArtifactReceipt, InstallSource, InstalledReceipt};

pub(super) const TEST_SYNC_TIMEOUT: Duration = Duration::from_secs(10);

/// `Barrier::wait()` の無期限待機を避け、パニックや早期失敗でもワーカースレッドを自動解放する RAII ガード。
pub(super) struct ReleaseGuard(Option<mpsc::SyncSender<()>>);

impl ReleaseGuard {
    pub(super) fn new(tx: mpsc::SyncSender<()>) -> Self {
        Self(Some(tx))
    }

    pub(super) fn release(mut self) {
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
pub(super) struct FakeCompiler {
    pub(super) fail: bool,
    pub(super) cancel_during: Option<Arc<AtomicBool>>,
}

impl FakeCompiler {
    pub(super) fn ok() -> Self {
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
pub(super) struct FakeDownloader {
    pub(super) payloads: HashMap<String, Vec<u8>>,
    pub(super) oversize_url: Option<String>,
    pub(super) slow_ms: u64,
    pub(super) on_start_tx: Option<Mutex<Option<mpsc::SyncSender<()>>>>,
    pub(super) on_release_rx: Option<Mutex<mpsc::Receiver<()>>>,
    pub(super) gate_fired: AtomicBool,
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

pub(super) fn is_lock_file_name(name: &str) -> bool {
    name == MODELS_LOCK_FILE
        || (name.starts_with(MODEL_LOCK_PREFIX) && name.ends_with(MODEL_LOCK_SUFFIX))
}

pub(super) fn non_lock_entries(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| !is_lock_file_name(n))
        .collect()
}

/// テストで小さい固定ファイルを直接インストール済みに組み立てるヘルパー。
pub(super) fn install_fake_ready(manager: &MlModelManager, id: MlModelId) -> InstalledReceipt {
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

pub(super) fn install_fake_ready_any(manager: &MlModelManager, id: MlModelId) -> InstalledReceipt {
    let m = manifest(id);
    if m.format == ModelPackageFormat::PrecompiledMlModelC {
        manager.ensure_models_dir().unwrap();
        let slug_dir = manager.models_dir().join(id.slug());
        fs::create_dir_all(&slug_dir).unwrap();
        let target = manager.install_target_dir(m);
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
            installed_at: now_ms_utc(),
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
    install_fake_ready(manager, id)
}

pub(super) fn make_tiny_pkg_manifest() -> (ModelManifest, Vec<u8>, Vec<u8>) {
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

pub(super) fn make_tiny_precompiled_manifest() -> (ModelManifest, Vec<u8>, Vec<u8>, Vec<u8>) {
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
