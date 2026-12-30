//! Core ML モデル取得・コンパイルの OS 非依存トレイトとエラー型（M32b-1）。

use std::path::Path;
use std::sync::atomic::AtomicBool;

use thiserror::Error;

/// モデル取得・コンパイル・検証・削除の失敗理由。
#[derive(Debug, Error)]
pub enum ModelError {
    /// この環境では利用できない。
    #[error("{0}")]
    Unsupported(String),
    /// 不正な指定・パス・構成。
    #[error("{0}")]
    Invalid(String),
    /// 同一モデルのダウンロード・導入・推論が進行中。
    #[error("{0}")]
    Busy(String),
    /// 利用者操作により中止した。
    #[error("AI モデルのダウンロードを中止しました")]
    Canceled,
    /// ネットワークまたは HTTP 取得の失敗。
    #[error("{0}")]
    Network(String),
    /// サイズ上限超過。
    #[error("{0}")]
    Limit(String),
    /// SHA-256 検証不一致（破損または改ざんの疑い）。
    #[error("ファイル {file} の SHA-256 が一致しません（期待 {expected}、実測 {actual}）")]
    DigestMismatch {
        file: String,
        expected: String,
        actual: String,
    },
    /// `.mlpackage` から `.mlmodelc` へのコンパイル失敗。
    #[error("{0}")]
    CompileFailed(String),
    /// 導入済みモデルの破損・不整合。
    #[error("{0}")]
    Corrupt(String),
    /// モデルが未導入。
    #[error("{0}")]
    NotInstalled(String),
    /// ファイル入出力エラー。
    #[error("入出力エラー: {0}")]
    Io(#[from] std::io::Error),
}

/// 1 ファイルのダウンロード結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadResult {
    /// 書き込んだ総バイト数。
    pub bytes_written: u64,
}

/// HTTPS ダウンロードの OS 非依存トレイト（macOS 本番は `kura_mac::MacModelDownloader`）。
pub trait ModelDownloader: Send + Sync {
    /// `url`（`https://` のみ）を `dest`（新規排他ファイル）へストリーミング取得する。
    ///
    /// - `expected_bytes` を超える受信は即座に中断して [`ModelError::Limit`] を返す。
    /// - `cancel` が `true` になったら速やかに中断し、書きかけファイルを削除して [`ModelError::Canceled`] を返す。
    fn download_file(
        &self,
        url: &str,
        dest: &Path,
        expected_bytes: u64,
        on_progress: &mut (dyn FnMut(u64, u64) + Send),
        cancel: &AtomicBool,
    ) -> Result<DownloadResult, ModelError>;
}

/// `.mlpackage` → `.mlmodelc` コンパイルの OS 非依存トレイト（macOS 本番は `kura_mac::MacModelCompiler`）。
pub trait ModelCompiler: Send + Sync {
    /// `mlpackage_dir` をコンパイルし、`output_mlmodelc_dir` に `.mlmodelc` ディレクトリを作成する。
    fn compile_mlpackage(
        &self,
        mlpackage_dir: &Path,
        output_mlmodelc_dir: &Path,
    ) -> Result<(), ModelError>;
}

/// 非 macOS やテスト用の未対応ダウンローダ。
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopModelDownloader;

impl ModelDownloader for NoopModelDownloader {
    fn download_file(
        &self,
        _url: &str,
        _dest: &Path,
        _expected_bytes: u64,
        _on_progress: &mut (dyn FnMut(u64, u64) + Send),
        _cancel: &AtomicBool,
    ) -> Result<DownloadResult, ModelError> {
        Err(ModelError::Unsupported(
            "この環境では AI モデルのダウンロードを利用できません".into(),
        ))
    }
}

/// 非 macOS やテスト用の未対応コンパイラ。
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopModelCompiler;

impl ModelCompiler for NoopModelCompiler {
    fn compile_mlpackage(
        &self,
        _mlpackage_dir: &Path,
        _output_mlmodelc_dir: &Path,
    ) -> Result<(), ModelError> {
        Err(ModelError::Unsupported(
            "この環境では Core ML モデルのコンパイルを利用できません".into(),
        ))
    }
}
