//! テスト用のダミー `EngineFactory`（Linux でも回る：固定の段だけの組と、小さな実行コンテキスト）。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use kura_core::edit::{CodecSet, EngineFactory, RuntimeConfig};
use kura_core::ml_worker::MlMaskProvider;

/// 呼ばれた回数と、渡された一時ファイルの保存場所を保持する。コーデックセットは既定で固定の段だけ、
/// [`FakeEngineFactory::with_codecs`] で作ったものはストアの組のコピー。
#[derive(Default)]
pub struct FakeEngineFactory {
    runtimes: AtomicUsize,
    work_dirs: Mutex<Vec<PathBuf>>,
    codecs: Option<Arc<Mutex<CodecSet>>>,
    /// 予算（None は 64 MiB）。
    budget: Option<u64>,
    /// テスト用 ML マスクプロバイダ（M26 段 3）。
    ml_provider: Option<Arc<dyn MlMaskProvider>>,
}

impl FakeEngineFactory {
    /// コーデックセットを `codecs` のコピーにする。
    pub fn with_codecs(codecs: Arc<Mutex<CodecSet>>) -> Self {
        Self {
            codecs: Some(codecs),
            ..Self::default()
        }
    }

    /// 予算を `bytes` にする（既定は 64 MiB）。
    pub fn with_budget(mut self, bytes: u64) -> Self {
        self.budget = Some(bytes);
        self
    }

    /// テスト用 ML マスクプロバイダを注入する（M26 段 3）。
    pub fn with_ml_provider(mut self, provider: Arc<dyn MlMaskProvider>) -> Self {
        self.ml_provider = Some(provider);
        self
    }

    /// 実行コンテキストの設定を作った回数。
    pub fn runtimes(&self) -> usize {
        self.runtimes.load(Ordering::SeqCst)
    }

    /// コーデックセットを作った回数。
    pub fn codec_builds(&self) -> usize {
        self.work_dirs().len()
    }

    /// コーデックセットを作るときに渡されたストア（順に）。
    pub fn work_dirs(&self) -> Vec<PathBuf> {
        self.work_dirs.lock().unwrap().clone()
    }
}

impl EngineFactory for FakeEngineFactory {
    fn runtime_config(&self) -> RuntimeConfig {
        self.runtimes.fetch_add(1, Ordering::SeqCst);
        RuntimeConfig {
            cores: Some(2),
            budget: Some(self.budget.unwrap_or(64 << 20)),
            ..RuntimeConfig::default()
        }
    }

    fn codecs(&self, work_dir: &Path) -> CodecSet {
        self.work_dirs.lock().unwrap().push(work_dir.to_path_buf());
        match &self.codecs {
            Some(set) => set.lock().unwrap().clone(),
            None => CodecSet::pinned(),
        }
    }

    fn ml_mask_provider(&self) -> Option<Arc<dyn MlMaskProvider>> {
        self.ml_provider.clone()
    }
}
