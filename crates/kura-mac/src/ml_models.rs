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
        on_progress: &mut (dyn FnMut(u64, u64) + Send),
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

    #[test]
    fn compile_preserves_preexisting_dst_and_empty_host_url_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.mlpackage");
        std::fs::create_dir_all(&src).unwrap();
        let existing_dst = dir.path().join("existing.mlmodelc");
        std::fs::create_dir_all(&existing_dst).unwrap();
        let sentinel = existing_dst.join("keep.txt");
        std::fs::write(&sentinel, b"must-survive").unwrap();

        let err = MacModelCompiler
            .compile_mlpackage(&src, &existing_dst)
            .unwrap_err();
        #[cfg(target_os = "macos")]
        assert!(matches!(err, ModelError::Invalid(_)), "{err:?}");
        #[cfg(not(target_os = "macos"))]
        assert!(matches!(err, ModelError::Unsupported(_)), "{err:?}");
        // 既存の dstURL は決して削除・破壊されないこと（M1）
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"must-survive");

        // 空ホスト URL は HTTPS でも拒否されること
        let dest = dir.path().join("empty_host.bin");
        let cancel = AtomicBool::new(false);
        let url_err = MacModelDownloader
            .download_file("https:///no-host", &dest, 1024, &mut |_, _| {}, &cancel)
            .unwrap_err();
        #[cfg(target_os = "macos")]
        assert!(matches!(url_err, ModelError::Invalid(_)), "{url_err:?}");
        #[cfg(not(target_os = "macos"))]
        assert!(matches!(url_err, ModelError::Unsupported(_)), "{url_err:?}");
        assert!(!dest.exists());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn download_cancel_timer_and_delegate_teardown_sync_before_return() {
        use std::net::TcpListener;
        use std::sync::Arc;
        use std::sync::atomic::Ordering;
        use std::time::Duration;

        // ローカルループバックで接続だけ受理して応答を返さない擬似サーバを立て、
        // 50ms キャンセルタイマー発火前後の複数反復で FFI 返却後にスタック変数（progress_ctx /
        // cancel_ctx）を即破棄しても UAF・残骸ファイル・ハングが一切起きないことを検証する（C1/C2）。
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let stop_server = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop_server);
        listener.set_nonblocking(true).unwrap();
        let srv = std::thread::spawn(move || {
            let mut held = Vec::new();
            while !stop_bg.load(Ordering::Acquire) {
                if let Ok((stream, _)) = listener.accept() {
                    held.push(stream);
                } else {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            drop(held);
        });

        let dir = tempfile::tempdir().unwrap();
        let url = format!("https://127.0.0.1:{}/model.bin", addr.port());
        for i in 0..4u32 {
            let dest = dir.path().join(format!("part-{i}.bin"));
            let cancel = Arc::new(AtomicBool::new(false));
            let cancel_bg = Arc::clone(&cancel);
            let delay_ms = 35 + u64::from(i) * 15;
            let canceller = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(delay_ms));
                cancel_bg.store(true, Ordering::Release);
            });
            let mut progress_hits = 0u64;
            let mut cb = |got: u64, _total: u64| {
                progress_hits = progress_hits.saturating_add(got);
            };
            let res = MacModelDownloader.download_file(&url, &dest, 1024, &mut cb, &cancel);
            // FFI 返却直後に progress_hits / cb / cancel のスコープを抜ける
            drop(cb);
            canceller.join().unwrap();
            assert!(
                matches!(res, Err(ModelError::Canceled | ModelError::Network(_))),
                "iter={i}: {res:?}"
            );
            assert!(!dest.exists(), "書きかけファイルが残骸として残らないこと");
        }
        stop_server.store(true, Ordering::Release);
        srv.join().unwrap();
    }

    #[test]
    fn download_callback_requires_send_trait_bound() {
        fn assert_send_cb<D: ModelDownloader>(
            d: &D,
            cb: &mut (dyn FnMut(u64, u64) + Send),
            cancel: &AtomicBool,
        ) {
            let _ = d.download_file("http://invalid", Path::new("/tmp/x"), 0, cb, cancel);
        }
        let cancel = AtomicBool::new(true);
        let mut count = 0u64;
        let mut cb = |a: u64, _b: u64| {
            count += a;
        };
        assert_send_cb(&MacModelDownloader, &mut cb, &cancel);
        assert_eq!(count, 0);
    }
}
