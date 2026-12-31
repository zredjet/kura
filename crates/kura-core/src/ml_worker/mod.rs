//! 機械学習（ML）マスク生成の別プロセスワーカー `--kura-ml-worker`（M26 段 2。docs/editing.md §26.1・§26.2、
//! docs/architecture.md §7、ADR-272）。
//!
//! - `kura-engine` は OS・ML を一切未知の純粋決定コアのまま保ち、Apple Vision 等の推論処理はすべて
//!   別プロセスワーカーへ隔離する。プロセス終了時に macOS が Vision／ANE／Metal メモリを 100% OS へ返却する。
//! - 24MP `Rgba8`（96 MiB）は `staging/ml-<pid>-<seq>/` 一時ファイル経由で受け渡し、標準入出力は上限 64 KiB の
//!   長さ付き JSON ヘッダのみとする。
//! - `crates/kura-core/` には `#[cfg(target_os)]` を書かず、OS 固有実装（`kura_mac::VisionMlBackend`）は
//!   [`MlBackend`] トレイト経由で各 `main.rs` から注入する。テスト用バイナリ `kura-ml-worker` により Linux CI でも
//!   全プロセス隔離・中止・タイムアウト・クラッシュ・`AllocMeter` 超過テストが動作する。

pub mod birefnet;
pub mod child;
pub mod fuzz;
pub mod inpaint;
pub mod parent;
pub mod resize;
pub mod sam2;
pub mod wire;

use std::ffi::OsStr;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use kura_engine::Monitor;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use crate::codec_ext::svg_worker::{AllocMeter, WorkerCommand};
pub use parent::ProcessMlMaskProvider;
pub use resize::resize_gray8_bilinear;

/// ワーカーとして起動するコマンドライン引数（`<アプリ> --kura-ml-worker`）。
pub const WORKER_ARG: &str = "--kura-ml-worker";

/// 親の既定タイムアウト上限（30 秒：初回 ANE 準備と M1 相当 24MP を見込む）。
pub const DEFAULT_DEADLINE: Duration = Duration::from_secs(30);

/// 親が落ちたときに子が自発終了するまでの猶予（`deadline + SELF_GRACE`）。
pub const SELF_GRACE: Duration = Duration::from_secs(2);

/// 確保上限超過時のエラー文言。
pub const MEMORY_LIMIT: &str = "AI 処理でメモリの上限を超えました";

/// タイムアウト超過時のエラー文言。
pub const TIME_LIMIT: &str = "AI 処理に時間がかかりすぎます";

/// 子が自発終了するときの終了コード（EX_TEMPFAIL）。
const SELF_DEADLINE_EXIT: i32 = 75;

/// 要求 JSON ヘッダを読み取るまでの初期確保上限（16 MiB）。
const REQUEST_ALLOWANCE: u64 = 16 << 20;

/// ML マスク／修復生成器の識別子（M26 Vision + M32b Core ML）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MlGenerator {
    /// Apple Vision `VNGenerateForegroundInstanceMaskRequest`（被写体・背景削除）。
    #[serde(rename = "vision.foreground/1")]
    Foreground,
    /// Apple Vision `VNGeneratePersonSegmentationRequest`（人物選択）。
    #[serde(rename = "vision.person/1")]
    Person,
    /// Core ML LaMa 修復（`LaMa512.mlpackage`、M32b-2）。
    #[serde(rename = "coreml.lama/1")]
    Lama,
    /// Core ML SAM 2.1 クリック選択（`apple/coreml-sam2.1-tiny`、M32b-3）。
    #[serde(rename = "coreml.sam2/1")]
    Sam2,
    /// Core ML BiRefNet 高品質切り抜き（`Thuul/birefnet-lite-coreml`、M32b-4）。
    #[serde(rename = "coreml.birefnet/1")]
    BiRefNet,
}

impl MlGenerator {
    /// 仕様・台帳上の固定識別子文字列（[`Self::as_str`] と同値）。
    pub const fn id(self) -> &'static str {
        self.as_str()
    }

    /// 仕様・台帳上の固定識別子文字列。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Foreground => "vision.foreground/1",
            Self::Person => "vision.person/1",
            Self::Lama => "coreml.lama/1",
            Self::Sam2 => "coreml.sam2/1",
            Self::BiRefNet => "coreml.birefnet/1",
        }
    }

    /// 文字列から生成器識別子へ変換する。
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "vision.foreground/1" => Some(Self::Foreground),
            "vision.person/1" => Some(Self::Person),
            "coreml.lama/1" => Some(Self::Lama),
            "coreml.sam2/1" => Some(Self::Sam2),
            "coreml.birefnet/1" => Some(Self::BiRefNet),
            _ => None,
        }
    }

    /// Core ML 外部モデルを使う生成器か。
    pub const fn is_coreml(self) -> bool {
        matches!(self, Self::Lama | Self::Sam2 | Self::BiRefNet)
    }

    /// 必要な Core ML モデル ID（Apple Vision は `None`）。
    pub const fn requires_model_id(self) -> Option<crate::ml_models::MlModelId> {
        match self {
            Self::Foreground | Self::Person => None,
            Self::Lama => Some(crate::ml_models::MlModelId::Lama),
            Self::Sam2 => Some(crate::ml_models::MlModelId::Sam2),
            Self::BiRefNet => Some(crate::ml_models::MlModelId::BiRefNet),
        }
    }

    /// 現行ビルドで推論ランナーが実装済みか（Vision 2 種＋Core ML LaMa・SAM 2.1・BiRefNet-lite）。
    pub const fn is_implemented(self) -> bool {
        matches!(
            self,
            Self::Foreground | Self::Person | Self::Lama | Self::Sam2 | Self::BiRefNet
        )
    }
}

/// ワーカーへ渡す乗算済み `Rgba8` 入力画像の色空間。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MlColorSpace {
    /// sRGB。
    Srgb,
    /// Display P3。
    DisplayP3,
}

/// 推論バックエンドが返す生の `Gray8` マスク（人物セグメンテーションでは入力より小寸法になりうる）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawMask {
    /// マスクの幅（1 以上）。
    pub width: u32,
    /// マスクの高さ（1 以上）。
    pub height: u32,
    /// 行詰めの `Gray8` 画素列（`width * height` バイト）。
    pub pixels: Vec<u8>,
}

/// 推論バックエンドが返す生の修復パッチ（ストレート `Rgba8`、`bbox = [bx, by, bw, bh]`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawPatch {
    /// 元画像上の矩形 `[x, y, w, h]`（`w >= 1, h >= 1`）。
    pub bbox: [u32; 4],
    /// ストレート `Rgba8` 画素列（`bw * bh * 4` バイト、`mask == 0` は `[0, 0, 0, 0]`）。
    pub rgba_straight: Vec<u8>,
}

/// 推論バックエンドの実行環境メタデータ（`edit_ml_assets` 記録専用。文書 JSON には含めない）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MlBackendMeta {
    /// 実行時 OS 版（例：`"macOS 26.2"`）。
    pub os_version: String,
    /// 計算装置名（例：`"Apple Vision"`）。
    pub compute_device: String,
}

/// 推論バックエンド（子プロセス内部）のエラー。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MlBackendError {
    /// 未対応環境・未対応生成器。
    #[error("{0}")]
    Unsupported(String),
    /// 必要な Core ML モデルが未導入・欠損または破損している。
    #[error("{message}")]
    ModelUnavailable { corrupt: bool, message: String },
    /// 不正な入力。
    #[error("{0}")]
    Invalid(String),
    /// 制限超過。
    #[error("{0}")]
    Limit(String),
    /// 推論失敗。
    #[error("{0}")]
    Failed(String),
}

/// 子プロセス内で実際の推論を行うバックエンド（macOS 本番は `kura_mac::VisionMlBackend`）。
pub trait MlBackend: Send + Sync {
    /// 実行環境のメタデータを返す。
    fn env_meta(&self) -> MlBackendMeta;

    /// 生成器に応じた実行環境のメタデータを返す（既定は [`Self::env_meta`]）。
    fn env_meta_for(&self, _generator: MlGenerator) -> MlBackendMeta {
        self.env_meta()
    }

    /// `Rgba8` 画像（`width * height * 4` バイト）から `Gray8` マスクを推論する。
    /// Vision は乗算済み `Rgba8`（`model_dir = None`）、BiRefNet はストレート `Rgba8` とモデルディレクトリを受け取る。
    /// 検出対象 0 件または全画素 0 のときは `Ok(None)` を返す。
    fn run(
        &self,
        generator: MlGenerator,
        color_space: MlColorSpace,
        rgba: &[u8],
        width: u32,
        height: u32,
        model_dir: Option<&std::path::Path>,
    ) -> Result<Option<RawMask>, MlBackendError>;

    /// ストレート `Rgba8` 画像と等倍 `Gray8` マスクから修復パッチを生成する（M32b-2 LaMa 用）。
    /// マスクが全画素 0 のときは `Ok(None)` を返す。
    #[allow(clippy::too_many_arguments)]
    fn run_patch(
        &self,
        generator: MlGenerator,
        _color_space: MlColorSpace,
        _rgba_straight: &[u8],
        _mask_gray8: &[u8],
        _width: u32,
        _height: u32,
        _model_dir: &std::path::Path,
    ) -> Result<Option<RawPatch>, MlBackendError> {
        Err(MlBackendError::Unsupported(format!(
            "修復パッチ生成（{}）はこのバックエンドでは未対応です",
            generator.as_str()
        )))
    }

    /// ストレート `Rgba8` 画像から SAM 2.1 の 8.00 MiB 埋め込みテンソル群を `out_emb_dir` へ書き出す（M32b-3）。
    #[allow(clippy::too_many_arguments)]
    fn run_sam_encode(
        &self,
        generator: MlGenerator,
        _color_space: MlColorSpace,
        _rgba_straight: &[u8],
        _width: u32,
        _height: u32,
        _model_dir: &std::path::Path,
        _out_emb_dir: &std::path::Path,
    ) -> Result<(), MlBackendError> {
        Err(MlBackendError::Unsupported(format!(
            "埋め込みエンコード（{}）はこのバックエンドでは未対応です",
            generator.as_str()
        )))
    }

    /// キャッシュ済み 8.00 MiB 埋め込み（`emb_dir`）と点プロンプト（`1..=14` 点）から
    /// `256×256` `Gray8` マスクを生成する（M32b-3）。全画素 0 時は `Ok(None)`。
    #[allow(clippy::too_many_arguments)]
    fn run_sam_decode(
        &self,
        generator: MlGenerator,
        _src_width: u32,
        _src_height: u32,
        _points: &[sam2::SamPoint],
        _model_dir: &std::path::Path,
        _emb_dir: &std::path::Path,
    ) -> Result<Option<RawMask>, MlBackendError> {
        Err(MlBackendError::Unsupported(format!(
            "クリック選択デコード（{}）はこのバックエンドでは未対応です",
            generator.as_str()
        )))
    }
}

/// 親側から [`MlMaskProvider`] へ渡す ML マスク生成要求。
///
/// 24MP（96 MiB）級の乗算済み `Rgba8` バッファを所有権で受け取り、一時ファイル `input.raw` 書き出し直後に
/// 子プロセス起動より先に解放できるようにする（docs/editing.md §26.2）。
#[derive(Debug, Clone)]
pub struct MlMaskRequest {
    /// 生成器識別子。
    pub generator: MlGenerator,
    /// 入力画像の色空間。
    pub color_space: MlColorSpace,
    /// 入力画像の幅（px）。
    pub width: u32,
    /// 入力画像の高さ（px）。
    pub height: u32,
    /// 乗算済み `Rgba8` 生バイト列（`width * height * 4` バイト）。一時ファイル書き出し後に即解放される。
    pub rgba_premultiplied: Vec<u8>,
    /// 一時フォルダ `ml-<pid>-<seq>/` を置くライブラリの `staging/` ディレクトリ。
    pub staging_dir: PathBuf,
}

/// 非空マスクの生成結果（決定的 `Gray8` PNG バイト列＋環境メタデータ）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MlGeneratedMask {
    /// `CodecSet::pinned().encode_bytes`（`png-kura-enc/1`）で符号化した決定的 `Gray8` PNG。
    pub png_bytes: Vec<u8>,
    /// 出力マスクの幅（入力幅と一致）。
    pub width: u32,
    /// 出力マスクの高さ（入力高さと一致）。
    pub height: u32,
    /// 非ゼロ画素数（1 以上）。
    pub non_zero_pixels: u64,
    /// 実行時 OS 版。
    pub os_version: String,
    /// 実行装置情報。
    pub compute_device: String,
    /// 子側処理時間（ミリ秒）。
    pub elapsed_ms: u64,
}

/// [`MlMaskProvider::generate_mask`] の正常戻り値。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MlMaskOutcome {
    /// 非空マスクを生成した。
    Generated(MlGeneratedMask),
    /// 対象が見つからない、または全画素 0（文書・台帳を変更しない）。
    Empty,
}

/// 親側から [`MlMaskProvider::generate_patch`] へ渡す修復パッチ生成要求（M32b-2 LaMa）。
#[derive(Debug, Clone)]
pub struct MlPatchRequest {
    /// 生成器識別子（`MlGenerator::Lama`）。
    pub generator: MlGenerator,
    /// 入力画像の色空間。
    pub color_space: MlColorSpace,
    /// 入力画像の幅（px）。
    pub width: u32,
    /// 入力画像の高さ（px）。
    pub height: u32,
    /// ストレート `Rgba8` 生バイト列（`width * height * 4` バイト）。一時ファイル書き出し後に即解放される。
    pub rgba_straight: Vec<u8>,
    /// 等倍 `Gray8` マスク（`width * height` バイト、`> 0` が修復対象）。一時ファイル書き出し後に即解放される。
    pub mask_gray8: Vec<u8>,
    /// 一時フォルダ `ml-<pid>-<seq>/` を置くライブラリの `staging/` ディレクトリ。
    pub staging_dir: PathBuf,
}

/// 非空修復パッチの生成結果（決定的ストレート `Rgba8` PNG バイト列＋`bbox`＋環境メタデータ）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MlGeneratedPatch {
    /// `CodecSet::pinned().encode_bytes`（`png-kura-enc/1`）で符号化した決定的ストレート `Rgba8` PNG。
    pub png_bytes: Vec<u8>,
    /// 元画像上の配置矩形 `[bx, by, bw, bh]`。
    pub bbox: [u32; 4],
    /// 出力パッチの幅（`bbox[2]` と一致）。
    pub width: u32,
    /// 出力パッチの高さ（`bbox[3]` と一致）。
    pub height: u32,
    /// 非透明画素数（1 以上）。
    pub non_zero_pixels: u64,
    /// 実行時 OS 版。
    pub os_version: String,
    /// 実行装置情報。
    pub compute_device: String,
    /// 子側処理時間（ミリ秒）。
    pub elapsed_ms: u64,
}

/// [`MlMaskProvider::generate_patch`] の正常戻り値。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MlPatchOutcome {
    /// 非空修復パッチを生成した。
    Generated(MlGeneratedPatch),
    /// マスクが全画素 0（文書・台帳を変更しない）。
    Empty,
}

/// 親側から [`MlMaskProvider::sam_encode`] へ渡す SAM 2.1 Stage 1 エンコード要求（M32b-3）。
#[derive(Debug, Clone)]
pub struct MlSamEncodeRequest {
    /// 入力画像の色空間。
    pub color_space: MlColorSpace,
    /// 入力画像の幅（px）。
    pub width: u32,
    /// 入力画像の高さ（px）。
    pub height: u32,
    /// ストレート `Rgba8` 生バイト列（`width * height * 4` バイト）。一時ファイル書き出し後に即解放される。
    pub rgba_straight: Vec<u8>,
    /// 内容アドレス埋め込みキャッシュキー（64 桁 16 進 BLAKE3）。
    pub cache_key: String,
    /// ライブラリの `staging/` ディレクトリ。
    pub staging_dir: PathBuf,
}

/// [`MlMaskProvider::sam_encode`] の正常戻り値。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MlSamEncodeOutcome {
    /// 原子的に公開・検証済みの埋め込みキャッシュディレクトリ（`staging/sam2-emb/<key>/`）。
    pub embedding_dir: PathBuf,
    /// 実行時 OS 版。
    pub os_version: String,
    /// 実行装置情報。
    pub compute_device: String,
    /// 子側処理時間（ミリ秒）。
    pub elapsed_ms: u64,
}

/// 親側から [`MlMaskProvider::sam_decode`] へ渡す SAM 2.1 Stage 2 デコード要求（M32b-3）。
/// 画像本体 `input.raw` は一切書き出さず、`embedding_dir` と点列のみを渡す。
#[derive(Debug, Clone)]
pub struct MlSamDecodeRequest {
    /// 元画像の幅（px）。
    pub width: u32,
    /// 元画像の高さ（px）。
    pub height: u32,
    /// クリック点プロンプト（`1..=14` 点）。
    pub points: Vec<sam2::SamPoint>,
    /// 検証済み埋め込みキャッシュディレクトリ（`staging/sam2-emb/<key>/`）。
    pub embedding_dir: PathBuf,
    /// ライブラリの `staging/` ディレクトリ（出力 PNG 一時フォルダ作成用）。
    pub staging_dir: PathBuf,
}

/// [`MlMaskProvider::generate_mask`] の失敗理由。
#[derive(Debug, Error)]
pub enum MlWorkerError {
    /// 別の ML ワーカーが実行中（同時実行 1 本上限）。
    #[error("{0}")]
    Busy(String),
    /// 利用者操作による中止（`SIGKILL` 済み）。
    #[error("ML 処理を中止しました")]
    Canceled,
    /// タイムアウト上限超過（`SIGKILL` 済み）。
    #[error("{0}")]
    Timeout(String),
    /// ワーカーの `AllocMeter` 確保上限超過またはメモリ不足。
    #[error("{0}")]
    MemoryLimit(String),
    /// 画像画素数上限など処理制限超過。
    #[error("{0}")]
    Limit(String),
    /// ワーカー実行ファイルが見つからない・起動不能・別ビルド不一致。
    #[error("{0}")]
    Unavailable(String),
    /// 未対応環境・未対応生成器。
    #[error("{0}")]
    Unsupported(String),
    /// 必要な Core ML モデルが未導入または破損している（UI が設定画面「AIモデル」へ誘導する）。
    #[error("{message}")]
    ModelUnavailable {
        model_id: String,
        corrupt: bool,
        message: String,
    },
    /// 不正な入力引数・寸法。
    #[error("{0}")]
    Invalid(String),
    /// ワーカーの異常終了・破損応答・推論失敗。
    #[error("{0}")]
    Failed(String),
    /// 一時ファイル入出力失敗。
    #[error("入出力エラー: {0}")]
    Io(#[from] std::io::Error),
}

/// 親側（`kura-core` エディタ・テスト）が ML マスク生成を依頼する OS 非依存トレイト。
pub trait MlMaskProvider: Send + Sync {
    /// 指定生成器をこのプロバイダが実行できるか（既定では [`MlGenerator::is_implemented`]）。
    /// バッチ・エディタがデコードやワーカー起動の前に未実装生成器を早期スキップするために使う。
    fn supports(&self, generator: MlGenerator) -> bool {
        generator.is_implemented()
    }

    /// 要求に従い、等倍の決定的 `Gray8` マスク PNG を生成する。
    fn generate_mask(
        &self,
        req: MlMaskRequest,
        mon: &dyn Monitor,
    ) -> Result<MlMaskOutcome, MlWorkerError>;

    /// 要求に従い、クロップ領域の決定的ストレート `Rgba8` 修復パッチ PNG を生成する（M32b-2 LaMa）。
    fn generate_patch(
        &self,
        req: MlPatchRequest,
        _mon: &dyn Monitor,
    ) -> Result<MlPatchOutcome, MlWorkerError> {
        Err(MlWorkerError::Unsupported(format!(
            "修復パッチ生成（{}）はこのプロバイダでは未対応です",
            req.generator.as_str()
        )))
    }

    /// SAM 2.1 Stage 1: 画像をエンコードし `staging/sam2-emb/<key>/` へ原子的に公開する（M32b-3）。
    fn sam_encode(
        &self,
        _req: MlSamEncodeRequest,
        _mon: &dyn Monitor,
    ) -> Result<MlSamEncodeOutcome, MlWorkerError> {
        Err(MlWorkerError::Unsupported(
            "SAM 2.1 埋め込みエンコードはこのプロバイダでは未対応です".into(),
        ))
    }

    /// SAM 2.1 Stage 2: キャッシュ済み埋め込みと点プロンプトから等倍の決定的 `Gray8` マスク PNG を生成する（M32b-3）。
    fn sam_decode(
        &self,
        _req: MlSamDecodeRequest,
        _mon: &dyn Monitor,
    ) -> Result<MlMaskOutcome, MlWorkerError> {
        Err(MlWorkerError::Unsupported(
            "SAM 2.1 クリック選択デコードはこのプロバイダでは未対応です".into(),
        ))
    }
}

/// 親と子が同一ビルドであることを確認するビルド識別子（`protocol`・`core` 版・`engine` 版・`profile`・`arch`）。
pub fn build_stamp() -> String {
    serde_json::json!({
        "protocol": wire::PROTOCOL_VERSION,
        "core": env!("CARGO_PKG_VERSION"),
        "engine": kura_engine::VERSION,
        "profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "arch": std::env::consts::ARCH,
    })
    .to_string()
}

/// 子プロセスの `AllocMeter` 上限式：`max(input_bytes + w * h, w * h * 3) + 64 MiB`（docs/editing.md §26.2）。
pub fn alloc_limit_bytes(width: u32, height: u32) -> u64 {
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    let input_bytes = pixels.saturating_mul(4);
    input_bytes
        .saturating_add(pixels)
        .max(pixels.saturating_mul(3))
        .saturating_add(64 << 20)
}

/// 修復パッチ用子プロセスの `AllocMeter` 上限式：`input(4*px) + mask(px) + patch(最大4*px) + 64 MiB`。
pub fn alloc_limit_bytes_patch(width: u32, height: u32) -> u64 {
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    pixels.saturating_mul(9).saturating_add(64 << 20)
}

/// SAM 2.1 Stage 1（エンコード）子プロセスの `AllocMeter` 上限式：`input(4*px) + 80 MiB`。
pub fn alloc_limit_bytes_sam_encode(width: u32, height: u32) -> u64 {
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    pixels.saturating_mul(4).saturating_add(80 << 20)
}

/// SAM 2.1 Stage 2（デコード）子プロセスの `AllocMeter` 上限式（`input.raw` 読込なし）：`mask(2*px) + 80 MiB`。
pub fn alloc_limit_bytes_sam_decode(width: u32, height: u32) -> u64 {
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    pixels.saturating_mul(2).saturating_add(80 << 20)
}

/// コマンドライン引数が厳密に `<exe> --kura-ml-worker`（追加引数なし）か。各 `main.rs` の先頭で判定する。
pub fn is_worker_invocation() -> bool {
    let mut args = std::env::args_os().skip(1);
    args.next().as_deref() == Some(OsStr::new(WORKER_ARG)) && args.next().is_none()
}

/// 子プロセスとして 1 要求を処理し終了する（`src-tauri`・`kura-devtools` の `main.rs` から呼ぶ）。
pub fn serve(backend: &dyn MlBackend, meter: &'static AllocMeter) -> ExitCode {
    serve_with_stamp(backend, &build_stamp(), meter)
}

/// 任意のビルド識別子 `stamp` で子プロセス 1 要求を処理する（テストバイナリの別ビルド検証用）。
pub fn serve_with_stamp(
    backend: &dyn MlBackend,
    stamp: &str,
    meter: &'static AllocMeter,
) -> ExitCode {
    meter.start(REQUEST_ALLOWANCE);
    let metered = counts_allocations(meter);
    let mut input = std::io::stdin().lock();
    let mut output = std::io::BufWriter::with_capacity(64 << 10, std::io::stdout().lock());
    let request = wire::read_request(&mut input, stamp);
    if let Ok(r) = &request {
        exit_after(Duration::from_millis(r.deadline_ms).saturating_add(SELF_GRACE));
    }
    let written = child::serve_request(backend, stamp, request, Some(meter), metered, &mut output)
        .and_then(|()| output.flush());
    match written {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "ML 応答を書けません: {e}");
            ExitCode::from(2)
        }
    }
}

/// `after` 経過後にこの子プロセスを自発終了する（親プロセス死亡時の残留防止）。
fn exit_after(after: Duration) {
    let spawned = std::thread::Builder::new()
        .name("kura-ml-worker-deadline".into())
        .spawn(move || {
            std::thread::sleep(after);
            let _ = writeln!(
                std::io::stderr(),
                "ML ワーカーが時間上限を過ぎたため終了します"
            );
            std::process::exit(SELF_DEADLINE_EXIT);
        });
    if spawned.is_err() {
        let _ = writeln!(
            std::io::stderr(),
            "ML ワーカーの自発終了スレッドを起動できません"
        );
    }
}

/// 確保器が `meter` を実際にカウントしているか小確保 1 回で検証する。
fn counts_allocations(meter: &AllocMeter) -> bool {
    let before = meter.used();
    let probe: Vec<u8> = std::hint::black_box(Vec::with_capacity(4_096));
    let counted = meter.used() >= before.saturating_add(4_096);
    drop(probe);
    counted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alloc_limit_formula_matches_spec_for_24mp_and_64mp() {
        // 24MP: input=96MB, w*h=24MB => max(120MB, 72MB) + 64 MiB
        let lim_24 = alloc_limit_bytes(6000, 4000);
        assert_eq!(lim_24, 120_000_000 + (64 << 20));
        // 64MP: input=256MB, w*h=64MB => max(320MB, 192MB) + 64 MiB
        let lim_64 = alloc_limit_bytes(8000, 8000);
        assert_eq!(lim_64, 320_000_000 + (64 << 20));
        // 1×1: max(5, 3) + 64 MiB
        assert_eq!(alloc_limit_bytes(1, 1), 5 + (64 << 20));
    }

    #[test]
    fn generator_round_trips() {
        use crate::ml_models::MlModelId;

        for (generator, expected_coreml, expected_model, expected_impl) in [
            (MlGenerator::Foreground, false, None, true),
            (MlGenerator::Person, false, None, true),
            (MlGenerator::Lama, true, Some(MlModelId::Lama), true),
            (MlGenerator::Sam2, true, Some(MlModelId::Sam2), true),
            (MlGenerator::BiRefNet, true, Some(MlModelId::BiRefNet), true),
        ] {
            assert_eq!(generator.id(), generator.as_str());
            assert_eq!(MlGenerator::parse(generator.as_str()), Some(generator));
            assert_eq!(generator.is_coreml(), expected_coreml);
            assert_eq!(generator.requires_model_id(), expected_model);
            assert_eq!(generator.is_implemented(), expected_impl);
        }
        assert_eq!(MlGenerator::parse("unknown/1"), None);
    }
}
