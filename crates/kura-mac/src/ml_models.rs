//! Core ML モデルの macOS 向け HTTPS ダウンロード・コンパイル実装（M32b-1。ADR-288）。
//!
//! macOS 以外では未対応を返すスタブになり、Linux CI でも警告ゼロでビルドできる。

use std::path::Path;
use std::sync::atomic::AtomicBool;

use kura_core::ml_models::{DownloadResult, ModelCompiler, ModelDownloader, ModelError};

/// `URLSession`（`ephemeral`・HTTPS 専用・リダイレクト HTTPS 強制）による [`ModelDownloader`] 実装。
#[derive(Debug, Clone, Copy, Default)]
pub struct MacModelDownloader;

/// `MLModel.compileModel(at:)` による [`ModelCompiler`] 実装。
#[derive(Debug, Clone, Copy, Default)]
pub struct MacModelCompiler;

#[cfg(target_os = "macos")]
fn map_download_err(err: kura_engine::codec::platform::BackendError) -> ModelError {
    use kura_engine::codec::platform::BackendError;
    match err {
        BackendError::Canceled => ModelError::Canceled,
        BackendError::Limit(m) => ModelError::Limit(m),
        BackendError::Invalid(m) => ModelError::Invalid(m),
        BackendError::Unsupported(m) => ModelError::Unsupported(m),
        BackendError::Failed(m) | BackendError::Mismatch(m) => ModelError::Network(m),
    }
}

#[cfg(target_os = "macos")]
fn map_compile_err(err: kura_engine::codec::platform::BackendError) -> ModelError {
    use kura_engine::codec::platform::BackendError;
    match err {
        BackendError::Canceled => ModelError::Canceled,
        BackendError::Limit(m) => ModelError::Limit(m),
        BackendError::Invalid(m) => ModelError::Invalid(m),
        BackendError::Unsupported(m) => ModelError::Unsupported(m),
        BackendError::Failed(m) | BackendError::Mismatch(m) => ModelError::CompileFailed(m),
    }
}

impl ModelDownloader for MacModelDownloader {
    fn download_file(
        &self,
        url: &str,
        dest: &Path,
        expected_bytes: u64,
        on_progress: &mut dyn FnMut(u64, u64),
        cancel: &AtomicBool,
    ) -> Result<DownloadResult, ModelError> {
        #[cfg(target_os = "macos")]
        {
            let bytes_written =
                crate::bridge::ml_download_file(url, dest, expected_bytes, on_progress, cancel)
                    .map_err(map_download_err)?;
            Ok(DownloadResult { bytes_written })
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (url, dest, expected_bytes, on_progress, cancel);
            Err(ModelError::Unsupported(
                "この環境では AI モデルのダウンロードを利用できません".into(),
            ))
        }
    }
}

impl ModelCompiler for MacModelCompiler {
    fn compile_mlpackage(
        &self,
        mlpackage_dir: &Path,
        output_mlmodelc_dir: &Path,
    ) -> Result<(), ModelError> {
        #[cfg(target_os = "macos")]
        {
            crate::bridge::ml_compile_model(mlpackage_dir, output_mlmodelc_dir)
                .map_err(map_compile_err)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (mlpackage_dir, output_mlmodelc_dir);
            Err(ModelError::Unsupported(
                "この環境では Core ML モデルのコンパイルを利用できません".into(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_https_and_pre_canceled_downloads_fail_safely_without_network() {
        let dir = tempfile::tempdir().unwrap();
        let dest_http = dir.path().join("http.bin");
        let cancel_false = AtomicBool::new(false);
        let err = MacModelDownloader
            .download_file(
                "http://example.invalid/model.bin",
                &dest_http,
                1024,
                &mut |_, _| {},
                &cancel_false,
            )
            .unwrap_err();
        #[cfg(target_os = "macos")]
        assert!(matches!(err, ModelError::Invalid(_)), "{err:?}");
        #[cfg(not(target_os = "macos"))]
        assert!(matches!(err, ModelError::Unsupported(_)), "{err:?}");
        assert!(!dest_http.exists());

        let dest_cancel = dir.path().join("cancel.bin");
        let cancel_true = AtomicBool::new(true);
        let err_c = MacModelDownloader
            .download_file(
                "https://huggingface.co/example/file.bin",
                &dest_cancel,
                1024,
                &mut |_, _| {},
                &cancel_true,
            )
            .unwrap_err();
        #[cfg(target_os = "macos")]
        assert!(matches!(err_c, ModelError::Canceled), "{err_c:?}");
        #[cfg(not(target_os = "macos"))]
        assert!(matches!(err_c, ModelError::Unsupported(_)), "{err_c:?}");
        assert!(!dest_cancel.exists());
    }

    #[test]
    fn compile_rejects_missing_or_invalid_mlpackage_without_creating_output() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.mlpackage");
        let out = dir.path().join("out.mlmodelc");
        let err = MacModelCompiler
            .compile_mlpackage(&missing, &out)
            .unwrap_err();
        #[cfg(target_os = "macos")]
        assert!(
            matches!(err, ModelError::Invalid(_) | ModelError::CompileFailed(_)),
            "{err:?}"
        );
        #[cfg(not(target_os = "macos"))]
        assert!(matches!(err, ModelError::Unsupported(_)), "{err:?}");
        assert!(!out.exists());

        // 空ディレクトリ（壊れた .mlpackage）のコンパイルもエラーになり出力を残さない
        let bogus = dir.path().join("bogus.mlpackage");
        std::fs::create_dir_all(&bogus).unwrap();
        let err2 = MacModelCompiler
            .compile_mlpackage(&bogus, &out)
            .unwrap_err();
        #[cfg(target_os = "macos")]
        assert!(matches!(err2, ModelError::CompileFailed(_)), "{err2:?}");
        #[cfg(not(target_os = "macos"))]
        assert!(matches!(err2, ModelError::Unsupported(_)), "{err2:?}");
        assert!(!out.exists());
    }
}
