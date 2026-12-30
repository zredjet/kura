//! Core ML モデルの静的管理（M32b-1。ADR-288）。
//!
//! - ネットワーク通信は利用者が明示的に「ダウンロード」を押したときのみ実行し、
//!   固定ピン留め HTTPS URL からの取得・全ファイル SHA-256 検証・`.mlpackage → .mlmodelc`
//!   コンパイル・`installed.json` 書出・原子的配置を一貫して管理する。
//! - 通信（[`ModelDownloader`]）と Core ML コンパイル（[`ModelCompiler`]）は OS 非依存トレイトで
//!   抽象化し、`kura-core` に `#[cfg(target_os)]` を持ち込まず Linux CI でも全テストを実行できる。

pub mod manager;
pub mod manifest;
pub mod sha256;
pub mod transport;

pub use manager::{
    CompiledArtifactReceipt, InstallSource, InstalledReceipt, MlModelManager, MlModelStatus,
    ModelDownloadReservation, ModelErrorAction, ModelInferenceLease, ModelLastError, ModelProgress,
    ModelProgressPhase,
};
pub use manifest::{
    CompiledBundleSpec, MlModelId, ModelFileSpec, ModelManifest, ModelPackageFormat, all_manifests,
    manifest,
};
pub use sha256::{Sha256, sha256_bytes, sha256_file, sha256_hex};
pub use transport::{
    DownloadResult, ModelCompiler, ModelDownloader, ModelError, NoopModelCompiler,
    NoopModelDownloader,
};
