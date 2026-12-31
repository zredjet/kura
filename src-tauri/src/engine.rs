//! エンジンの部品を作る API（kura-core の `EngineFactory`）の macOS の実装。ライブラリを開くたびに渡し、kura-core が
//! ライブラリごとの `EngineServices` を作る（内容は最初に使うときに作る）。

use std::path::Path;
use std::sync::Arc;

use kura_core::codec_ext::svg_worker::{self, WorkerCommand};
use kura_core::edit::{CodecSet, EngineFactory, RuntimeConfig};
use kura_core::ml_models::MlModelManager;

/// 物理メモリは kura-mac の `physical_memory`、コーデックセットは固定の段（SVG の文字はシステムのフォントを mmap して渡す）→
/// macOS（ImageIO・AudioToolbox）→ ffmpeg（設定で指定した場所を含めて探す）。SVG は、アプリ自身を `--kura-svg-worker` 付きで
/// 起動した別のプロセスで読み、時間の上限で止める（決定 23。`main.rs` がワーカーの入口）。ワーカーの実行ファイルは起動のたびに
/// kura-mac の `current_executable`（今の場所。動いているアプリを移す・改名しても追う）で求める。
#[derive(Default)]
pub struct MacEngineFactory {
    ml_models: Option<Arc<MlModelManager>>,
}

impl MacEngineFactory {
    /// Core ML モデル管理主体を持たない既定ファクトリ（テスト用）。
    #[cfg(test)]
    pub fn new() -> Self {
        Self { ml_models: None }
    }

    /// Core ML モデル管理主体を紐付けたファクトリを作る（M32b-1）。
    pub fn with_ml_models(ml_models: Arc<MlModelManager>) -> Self {
        Self {
            ml_models: Some(ml_models),
        }
    }
}

impl EngineFactory for MacEngineFactory {
    fn runtime_config(&self) -> RuntimeConfig {
        RuntimeConfig {
            physical_memory: kura_mac::physical_memory(),
            ..RuntimeConfig::default()
        }
    }

    fn codecs(&self, work_dir: &Path) -> CodecSet {
        let opts = kura_mac::pinned_options();
        let mut set = kura_mac::full_codec_set(&opts, work_dir);
        let worker = WorkerCommand::own_exe(kura_mac::current_executable);
        if let Err(e) = svg_worker::install(&mut set, &opts, worker) {
            tracing::error!("SVG のワーカーを準備できません: {e}");
        }
        set
    }

    fn durability(&self) -> std::sync::Arc<dyn kura_core::edit::Durability> {
        std::sync::Arc::new(kura_mac::MacDurability)
    }

    fn horizon_detector(&self) -> Option<std::sync::Arc<dyn kura_core::edit::HorizonDetector>> {
        Some(std::sync::Arc::new(kura_mac::MacHorizonDetector))
    }

    fn ml_mask_provider(&self) -> Option<std::sync::Arc<dyn kura_core::ml_worker::MlMaskProvider>> {
        let provider =
            kura_core::ml_worker::ProcessMlMaskProvider::own_exe(kura_mac::current_executable);
        let provider = match &self.ml_models {
            Some(models) => provider.with_ml_models(Arc::clone(models)),
            None => provider,
        };
        Some(Arc::new(provider))
    }

    fn ml_model_manager(&self) -> Option<Arc<MlModelManager>> {
        self.ml_models.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// アプリは libmalloc の省メモリの設定で動く（Info.plist の `LSEnvironment`。ADR-183。外すと音声の保存・エディタのメモリが
    /// 見積もりを超える）。
    #[test]
    fn the_app_runs_with_the_space_efficient_malloc() {
        let plist = include_str!("../Info.plist");
        let env = plist
            .split_once("<key>LSEnvironment</key>")
            .map(|(_, rest)| rest)
            .expect("LSEnvironment がない");
        let expected = format!("<key>{}</key>", kura_mac::SPACE_EFFICIENT_ENV);
        let (_, value) = env.split_once(&expected).expect("設定がない");
        assert!(value.trim_start().starts_with("<string>1</string>"));
    }

    /// 予算の元は物理メモリ、コーデックセットは macOS の段まで持つ。
    #[test]
    fn the_mac_factory_uses_physical_memory_and_platform_codecs() {
        let factory = MacEngineFactory::new();
        let config = factory.runtime_config();
        assert_eq!(config.physical_memory, kura_mac::physical_memory());
        assert!(config.physical_memory.is_some());
        let dir = tempfile::tempdir().unwrap();
        let codecs = factory.codecs(&dir.path().join("engine"));
        let heic = codecs
            .capabilities()
            .into_iter()
            .find(|c| c.format == "heic")
            .unwrap();
        assert!(
            heic.read
                .iter()
                .any(|r| r.codec == kura_mac::codec::IMAGEIO_DEC),
            "{:?}",
            heic.read
        );
    }
}
