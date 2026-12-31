//! 別プロセス ML ワーカー（親の側）：
//! - 同時実行上限 1 本（実行中の重複要求は `MlWorkerError::Busy` で即拒否）。
//! - `staging/ml-<pid>-<seq>/`（パーミッション `0700`・RAII [`TempDirGuard`] による確実削除）へ
//!   `input.raw`（乗算済み `Rgba8`）を書き出してから `tools::run_binary_kill` で子を起動する。
//! - 中止（`mon.canceled()`）・時間上限（既定 30 秒）時にプロセスグループごと即 `SIGKILL`＋`wait()` 回収する。
//! - 出力 `output.png` のビルド識別子・寸法・通常ファイル性・バイト長上限を検証してから返す。

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use kura_engine::codec::CodecSet;
use kura_engine::doc::DecodeOptions;
use kura_engine::value::PixelFormat;
use kura_engine::{Limits, Monitor, Shape};

use super::inpaint::validate_patch_bbox;
use super::sam2;
use super::wire::{
    self, MAX_DIM, MAX_PIXELS, MlOutputKind, PROTOCOL_VERSION, ReplyError, ReplyHead, ReplyReader,
    ReplyStatus, RequestHead, WireErrorCode,
};
use super::{
    DEFAULT_DEADLINE, MEMORY_LIMIT, MlGeneratedMask, MlGeneratedPatch, MlGenerator, MlMaskOutcome,
    MlMaskProvider, MlMaskRequest, MlPatchOutcome, MlPatchRequest, MlSamDecodeRequest,
    MlSamEncodeOutcome, MlSamEncodeRequest, MlWorkerError, SELF_DEADLINE_EXIT, TIME_LIMIT,
    WORKER_ARG, build_stamp,
};
use crate::codec_ext::svg_worker::WorkerCommand;
use crate::ml_models::{MlModelId, MlModelManager, ModelError};
use crate::tools::{self, Budget, RunError, RunOutcome, Stopped};

/// 呼び出しごとの一時ディレクトリ連番。
static WORK_SEQ: AtomicU64 = AtomicU64::new(1);

/// マスク出力 PNG ファイルの絶対上限（64MP 1ch 無圧縮相当 + ヘッダ余裕 128 MiB）。
const MAX_MASK_OUTPUT_PNG_BYTES: u64 = 128 << 20;

/// 修復パッチ出力 PNG ファイルの絶対上限（64MP Rgba8 無圧縮相当 256 MiB + ヘッダ余裕 = 320 MiB）。
const MAX_PATCH_OUTPUT_PNG_BYTES: u64 = 320 << 20;

/// 同時実行 1 本上限を守る RAII ガード。
struct BusyGuard {
    flag: Arc<AtomicBool>,
}

impl BusyGuard {
    fn try_acquire(flag: &Arc<AtomicBool>) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self {
                flag: Arc::clone(flag),
            })
    }
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
    }
}

/// 一時作業フォルダ `staging/ml-<pid>-<seq>/` を正常・エラー・中止・パニック全経路で削除する RAII ガード。
struct TempDirGuard {
    path: PathBuf,
    armed: bool,
}

impl TempDirGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// 別プロセス `--kura-ml-worker` を起動して ML マスク／修復パッチを生成する [`MlMaskProvider`] 実装。
#[derive(Clone)]
pub struct ProcessMlMaskProvider {
    cmd: WorkerCommand,
    stamp: String,
    deadline: Duration,
    busy: Arc<AtomicBool>,
    ml_models: Option<Arc<MlModelManager>>,
}

impl std::fmt::Debug for ProcessMlMaskProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessMlMaskProvider")
            .field("cmd", &self.cmd)
            .field("deadline", &self.deadline)
            .field("has_ml_models", &self.ml_models.is_some())
            .finish()
    }
}

impl ProcessMlMaskProvider {
    /// 指定コマンド `cmd` を使うプロバイダを作る（テスト用バイナリや任意引数向け）。
    pub fn new(cmd: WorkerCommand) -> Self {
        Self {
            cmd,
            stamp: build_stamp(),
            deadline: DEFAULT_DEADLINE,
            busy: Arc::new(AtomicBool::new(false)),
            ml_models: None,
        }
    }

    /// 自分の実行ファイルを起動ごとに `resolve` で求めて `--kura-ml-worker` 付きで起動するプロバイダを作る。
    pub fn own_exe(resolve: impl Fn() -> std::io::Result<PathBuf> + Send + Sync + 'static) -> Self {
        Self::new(WorkerCommand::resolved_by(resolve, [WORKER_ARG]))
    }

    /// Core ML モデル管理主体を紐付ける（M32b-2 LaMa 以降の推論リース・パス解決に使用）。
    pub fn with_ml_models(mut self, ml_models: Arc<MlModelManager>) -> Self {
        self.ml_models = Some(ml_models);
        self
    }

    /// タイムアウト上限を変更する（既定 30 秒）。
    pub fn with_deadline(mut self, deadline: Duration) -> Self {
        self.deadline = deadline;
        self
    }

    /// テスト用：ビルド識別子を上書きする（別ビルド検出テスト向け）。
    pub fn with_stamp(mut self, stamp: impl Into<String>) -> Self {
        self.stamp = stamp.into();
        self
    }

    /// 現在 ML ワーカーが実行中か。
    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }
}

impl ProcessMlMaskProvider {
    fn create_work_dir(
        &self,
        staging_dir: &Path,
    ) -> Result<(PathBuf, TempDirGuard), MlWorkerError> {
        fs::create_dir_all(staging_dir)?;
        let staging_abs = std::path::absolute(staging_dir)?;
        let seq = WORK_SEQ.fetch_add(1, Ordering::Relaxed);
        let work_dir = staging_abs.join(format!("ml-{}-{seq}", std::process::id()));
        DirBuilder::new().mode(0o700).create(&work_dir)?;
        let guard = TempDirGuard::new(work_dir.clone());
        Ok((work_dir, guard))
    }

    fn execute_worker(
        &self,
        head: &RequestHead,
        mon: &dyn Monitor,
    ) -> Result<ReplyHead, MlWorkerError> {
        let exe = self.cmd.exe().map_err(|e| {
            MlWorkerError::Unavailable(format!("ML ワーカーの実行ファイルが分かりません: {e}"))
        })?;
        let mut req_frame = Vec::new();
        wire::write_request(&mut req_frame, head)?;

        let mut reader = ReplyReader::new(&self.stamp);
        let budget = Budget {
            max_stdout: reader.max_len() as u64,
            stall: self.deadline,
            deadline: self.deadline,
        };
        let mut broken: Option<String> = None;
        let result = {
            let mut feed = |w: &mut dyn Write| w.write_all(&req_frame);
            let mut on_chunk = |chunk: &[u8]| -> Result<(), String> {
                reader.push(chunk).inspect_err(|e| broken = Some(e.clone()))
            };
            tools::run_binary_kill(
                &exe,
                self.cmd.args(),
                Path::new("/"),
                &budget,
                &|| mon.canceled(),
                Some(&mut feed),
                &mut on_chunk,
            )
        };

        let outcome = match result {
            Ok(outcome) => outcome,
            Err(RunError::Stopped(Stopped::Canceled)) => return Err(MlWorkerError::Canceled),
            Err(RunError::Stopped(Stopped::Deadline | Stopped::Stalled)) => {
                return Err(MlWorkerError::Timeout(TIME_LIMIT.into()));
            }
            Err(RunError::Stopped(Stopped::OutputLimit)) => {
                return Err(MlWorkerError::Failed(
                    "ML ワーカーの応答が上限を超えました".into(),
                ));
            }
            Err(RunError::Stopped(Stopped::Consumer)) => {
                if let Some(why) = reader.foreign() {
                    return Err(MlWorkerError::Unavailable(format!(
                        "{} は{why}",
                        exe.display()
                    )));
                }
                return Err(MlWorkerError::Failed(format!(
                    "ML ワーカーの応答が壊れています（{}）",
                    broken.unwrap_or_default()
                )));
            }
            Err(RunError::Stopped(Stopped::Lingering)) => {
                return Err(MlWorkerError::Failed("ML ワーカーが終了しません".into()));
            }
            Err(RunError::Spawn(e)) => {
                return Err(MlWorkerError::Unavailable(format!(
                    "{} を起動できません: {e}",
                    exe.display()
                )));
            }
            Err(RunError::Wait(e)) => {
                return Err(MlWorkerError::Failed(format!(
                    "ML ワーカーの終了を待てません（{e}）"
                )));
            }
        };

        if !outcome.status.success() {
            if outcome.status.code() == Some(SELF_DEADLINE_EXIT) {
                return Err(MlWorkerError::Timeout(TIME_LIMIT.into()));
            }
            let why = crashed(&outcome);
            if ran_out_of_memory(&outcome) {
                tracing::warn!(exe = %exe.display(), "ML ワーカーが確保上限を超えました（{why}）");
                return Err(MlWorkerError::MemoryLimit(MEMORY_LIMIT.into()));
            }
            tracing::warn!(exe = %exe.display(), "ML ワーカーが異常終了しました（{why}）");
            return Err(MlWorkerError::Failed(format!(
                "ML ワーカーが異常終了しました（{why}）"
            )));
        }

        match reader.finish() {
            Ok(r) => Ok(r),
            Err(ReplyError::Foreign(e)) => Err(MlWorkerError::Unavailable(format!(
                "{} は{e}",
                exe.display()
            ))),
            Err(ReplyError::Broken(e)) => Err(MlWorkerError::Failed(format!(
                "ML ワーカーの応答が壊れています（{e}）"
            ))),
        }
    }
}

fn map_wire_error(reply: ReplyHead, model_id: Option<MlModelId>) -> MlWorkerError {
    let msg = reply
        .message
        .unwrap_or_else(|| "ML ワーカーがエラーを返しました".into());
    match reply.error_code {
        Some(WireErrorCode::Foreign) => MlWorkerError::Unavailable(msg),
        Some(WireErrorCode::Unsupported) => MlWorkerError::Unsupported(msg),
        Some(WireErrorCode::ModelUnavailable) => MlWorkerError::ModelUnavailable {
            model_id: model_id.map(|m| m.id().to_string()).unwrap_or_default(),
            corrupt: reply.model_corrupt.unwrap_or(false),
            message: msg,
        },
        Some(WireErrorCode::Invalid) => MlWorkerError::Invalid(msg),
        Some(WireErrorCode::MemoryLimit) => MlWorkerError::MemoryLimit(msg),
        Some(WireErrorCode::Limit) => MlWorkerError::Limit(msg),
        Some(WireErrorCode::Io) => MlWorkerError::Io(std::io::Error::other(msg)),
        Some(WireErrorCode::Failed | WireErrorCode::Internal) | None => MlWorkerError::Failed(msg),
    }
}

fn map_model_lease_error(model_id: MlModelId, err: ModelError) -> MlWorkerError {
    match err {
        ModelError::NotInstalled(message) => MlWorkerError::ModelUnavailable {
            model_id: model_id.id().to_string(),
            corrupt: false,
            message,
        },
        ModelError::Corrupt(message) => MlWorkerError::ModelUnavailable {
            model_id: model_id.id().to_string(),
            corrupt: true,
            message,
        },
        ref d @ ModelError::DigestMismatch { .. } => MlWorkerError::ModelUnavailable {
            model_id: model_id.id().to_string(),
            corrupt: true,
            message: d.to_string(),
        },
        ModelError::Busy(m) => MlWorkerError::Busy(m),
        ModelError::Canceled => MlWorkerError::Canceled,
        ModelError::Unsupported(m) => MlWorkerError::Unsupported(m),
        ModelError::Invalid(m) => MlWorkerError::Invalid(m),
        ModelError::Limit(m) => MlWorkerError::Limit(m),
        ModelError::Network(m) | ModelError::CompileFailed(m) => MlWorkerError::Failed(m),
        ModelError::Io(e) => MlWorkerError::Io(e),
    }
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), MlWorkerError> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(bytes)?;
    f.flush()?;
    Ok(())
}

fn read_validated_output_png(
    output_path: &Path,
    max_bytes: u64,
    label: &str,
) -> Result<Vec<u8>, MlWorkerError> {
    let meta = fs::symlink_metadata(output_path)
        .map_err(|e| MlWorkerError::Failed(format!("出力{label}ファイルが見つかりません: {e}")))?;
    if !meta.file_type().is_file() {
        return Err(MlWorkerError::Failed(format!(
            "出力{label}ファイルが通常ファイルではありません"
        )));
    }
    if meta.len() == 0 || meta.len() > max_bytes {
        return Err(MlWorkerError::Failed(format!(
            "出力{label} PNG の大きさ（{} バイト）が範囲外です",
            meta.len()
        )));
    }
    // 開いた fd 上でも通常ファイル性・サイズ上限を再検証し、上限 + 1 バイトで打ち切って読む
    let f = fs::File::open(output_path)?;
    let fmeta = f.metadata()?;
    if !fmeta.file_type().is_file() {
        return Err(MlWorkerError::Failed(format!(
            "開いた出力{label}ファイルが通常ファイルではありません"
        )));
    }
    if fmeta.len() == 0 || fmeta.len() > max_bytes {
        return Err(MlWorkerError::Failed(format!(
            "開いた出力{label} PNG の大きさ（{} バイト）が範囲外です",
            fmeta.len()
        )));
    }
    let mut png_bytes = Vec::new();
    f.take(max_bytes.saturating_add(1))
        .read_to_end(&mut png_bytes)?;
    if png_bytes.is_empty() || (png_bytes.len() as u64) > max_bytes {
        return Err(MlWorkerError::Failed(format!(
            "出力{label} PNG の大きさ（{} バイト）が範囲外です",
            png_bytes.len()
        )));
    }
    Ok(png_bytes)
}

/// 出力 PNG バイト列の実ヘッダ形状（寸法・画素形式）と `non_zero_pixels` 範囲をヘッダ宣言値へ厳密照合する。
fn verify_output_png_shape(
    png_bytes: &[u8],
    expected_w: u32,
    expected_h: u32,
    expected_format: PixelFormat,
    non_zero_pixels: u64,
    label: &str,
) -> Result<(), MlWorkerError> {
    let total_pixels = u64::from(expected_w).saturating_mul(u64::from(expected_h));
    if non_zero_pixels == 0 || non_zero_pixels > total_pixels {
        return Err(MlWorkerError::Failed(format!(
            "出力{label}の非ゼロ画素数 {non_zero_pixels} が範囲（1..={total_pixels}）外です"
        )));
    }
    let (shape, _) = CodecSet::pinned()
        .shape(
            &mut std::io::Cursor::new(png_bytes),
            "png",
            &DecodeOptions::default(),
            &Limits::default(),
        )
        .map_err(|e| MlWorkerError::Failed(format!("出力{label} PNG のヘッダを読めません: {e}")))?;
    match shape {
        Shape::Image { w, h, fmt }
            if w.exact() == Some(u64::from(expected_w))
                && h.exact() == Some(u64::from(expected_h))
                && fmt == expected_format =>
        {
            Ok(())
        }
        other => Err(MlWorkerError::Failed(format!(
            "出力{label} PNG の実形状（{other:?}）が期待（{expected_w}×{expected_h} {expected_format:?}）と一致しません"
        ))),
    }
}

fn validate_dims(width: u32, height: u32) -> Result<u64, MlWorkerError> {
    if width == 0 || height == 0 || width > MAX_DIM || height > MAX_DIM {
        return Err(MlWorkerError::Invalid(format!(
            "画像寸法 {width}×{height} が対応範囲外です",
        )));
    }
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    if pixels > MAX_PIXELS {
        return Err(MlWorkerError::Limit(format!(
            "画像画素数 {pixels} が上限（{MAX_PIXELS}）を超えています"
        )));
    }
    Ok(pixels)
}

impl MlMaskProvider for ProcessMlMaskProvider {
    fn supports(&self, generator: MlGenerator) -> bool {
        match generator {
            MlGenerator::Foreground | MlGenerator::Person => true,
            MlGenerator::Lama | MlGenerator::Sam2 | MlGenerator::BiRefNet => {
                self.ml_models.is_some()
            }
        }
    }

    fn generate_mask(
        &self,
        req: MlMaskRequest,
        mon: &dyn Monitor,
    ) -> Result<MlMaskOutcome, MlWorkerError> {
        let MlMaskRequest {
            generator,
            color_space,
            width,
            height,
            rgba_premultiplied,
            staging_dir,
        } = req;
        if mon.canceled() {
            return Err(MlWorkerError::Canceled);
        }
        let pixels = validate_dims(width, height)?;
        let expected_bytes = usize::try_from(pixels.saturating_mul(4))
            .map_err(|_| MlWorkerError::Invalid("入力画像サイズが扱えません".into()))?;
        if rgba_premultiplied.len() != expected_bytes {
            return Err(MlWorkerError::Invalid(format!(
                "入力 Rgba8 バイト長が寸法と一致しません（期待 {expected_bytes}、実測 {}）",
                rgba_premultiplied.len()
            )));
        }

        if generator == MlGenerator::BiRefNet && self.ml_models.is_none() {
            return Err(MlWorkerError::Unsupported(
                "Core ML モデル管理主体が構成されていないため BiRefNet を実行できません".into(),
            ));
        }

        // 同時実行 1 本上限（重複要求は Busy で即拒否）
        let Some(_busy_guard) = BusyGuard::try_acquire(&self.busy) else {
            return Err(MlWorkerError::Busy(
                "ほかの ML 処理が実行中です。完了するか中止してからやり直してください".into(),
            ));
        };

        // BiRefNet は推論完了までモデル削除・置換を排他するため、モデルリースを子プロセス完了まで保持する
        let model_lease = if generator == MlGenerator::BiRefNet {
            let ml_models = self.ml_models.as_ref().ok_or_else(|| {
                MlWorkerError::Unsupported(
                    "Core ML モデル管理主体が構成されていないため BiRefNet を実行できません".into(),
                )
            })?;
            let lease = ml_models
                .acquire_inference_lease_cancellable(MlModelId::BiRefNet, Some(mon))
                .map_err(|e| map_model_lease_error(MlModelId::BiRefNet, e))?;
            if mon.canceled() {
                return Err(MlWorkerError::Canceled);
            }
            Some(lease)
        } else {
            None
        };
        let model_dir_str = match model_lease.as_ref() {
            Some(lease) => Some(
                lease
                    .model_dir()
                    .to_str()
                    .ok_or_else(|| {
                        MlWorkerError::Invalid("モデルパスが UTF-8 で表せません".into())
                    })?
                    .to_string(),
            ),
            None => None,
        };

        let (work_dir, _dir_guard) = self.create_work_dir(&staging_dir)?;
        let input_path = work_dir.join("input.raw");
        let output_path = work_dir.join("output.png");
        let input_path_str = input_path
            .to_str()
            .ok_or_else(|| MlWorkerError::Invalid("一時入力パスが UTF-8 で表せません".into()))?
            .to_string();
        let output_path_str = output_path
            .to_str()
            .ok_or_else(|| MlWorkerError::Invalid("一時出力パスが UTF-8 で表せません".into()))?
            .to_string();

        write_private_file(&input_path, &rgba_premultiplied)?;
        // 子プロセス起動前に親側の 96 MiB 級 Rgba8 バッファを即解放する（docs/editing.md §26.2）
        drop(rgba_premultiplied);

        if mon.canceled() {
            return Err(MlWorkerError::Canceled);
        }

        let head = RequestHead {
            protocol: PROTOCOL_VERSION,
            stamp: self.stamp.clone(),
            generator: generator.as_str().to_string(),
            params: serde_json::json!({}),
            width,
            height,
            color_space,
            input_path: input_path_str,
            output_path: output_path_str,
            deadline_ms: u64::try_from(self.deadline.as_millis()).unwrap_or(u64::MAX),
            output_kind: MlOutputKind::MaskGray8,
            model_dir: model_dir_str,
            mask_path: None,
            embedding_dir: None,
        };
        let reply = self.execute_worker(&head, mon)?;

        match reply.status {
            ReplyStatus::Empty => Ok(MlMaskOutcome::Empty),
            ReplyStatus::Error => Err(map_wire_error(reply, generator.requires_model_id())),
            ReplyStatus::Ok => {
                if reply.output_kind != MlOutputKind::MaskGray8 {
                    return Err(MlWorkerError::Failed(format!(
                        "ML ワーカーの出力種別 {:?} が期待（MaskGray8）と一致しません",
                        reply.output_kind
                    )));
                }
                if reply.bbox.is_some() {
                    return Err(MlWorkerError::Failed(
                        "MaskGray8 応答に予期しない bbox が含まれています".into(),
                    ));
                }
                if reply.width != width || reply.height != height {
                    return Err(MlWorkerError::Failed(format!(
                        "ML ワーカーの出力寸法 {}×{} が入力 {width}×{height} と一致しません",
                        reply.width, reply.height
                    )));
                }
                if reply.non_zero_pixels == 0 {
                    return Ok(MlMaskOutcome::Empty);
                }
                let png_bytes =
                    read_validated_output_png(&output_path, MAX_MASK_OUTPUT_PNG_BYTES, "マスク")?;
                verify_output_png_shape(
                    &png_bytes,
                    reply.width,
                    reply.height,
                    PixelFormat::Gray8,
                    reply.non_zero_pixels,
                    "マスク",
                )?;
                Ok(MlMaskOutcome::Generated(MlGeneratedMask {
                    png_bytes,
                    width: reply.width,
                    height: reply.height,
                    non_zero_pixels: reply.non_zero_pixels,
                    os_version: reply.os_version,
                    compute_device: reply.compute_device,
                    elapsed_ms: reply.elapsed_ms,
                }))
            }
        }
    }

    fn generate_patch(
        &self,
        req: MlPatchRequest,
        mon: &dyn Monitor,
    ) -> Result<MlPatchOutcome, MlWorkerError> {
        let MlPatchRequest {
            generator,
            color_space,
            width,
            height,
            rgba_straight,
            mask_gray8,
            staging_dir,
        } = req;
        if generator != MlGenerator::Lama {
            return Err(MlWorkerError::Unsupported(format!(
                "修復パッチ生成は {} に対応していません",
                generator.as_str()
            )));
        }
        if mon.canceled() {
            return Err(MlWorkerError::Canceled);
        }
        let pixels = validate_dims(width, height)?;
        let expected_rgba = usize::try_from(pixels.saturating_mul(4))
            .map_err(|_| MlWorkerError::Invalid("入力画像サイズが扱えません".into()))?;
        let expected_mask = usize::try_from(pixels)
            .map_err(|_| MlWorkerError::Invalid("補助マスクサイズが扱えません".into()))?;
        if rgba_straight.len() != expected_rgba {
            return Err(MlWorkerError::Invalid(format!(
                "入力 Rgba8 バイト長が寸法と一致しません（期待 {expected_rgba}、実測 {}）",
                rgba_straight.len()
            )));
        }
        if mask_gray8.len() != expected_mask {
            return Err(MlWorkerError::Invalid(format!(
                "補助マスクのバイト長が寸法と一致しません（期待 {expected_mask}、実測 {}）",
                mask_gray8.len()
            )));
        }
        let Some(ml_models) = self.ml_models.as_ref() else {
            return Err(MlWorkerError::Unsupported(
                "Core ML モデル管理主体が構成されていないため修復を実行できません".into(),
            ));
        };

        // 同時実行 1 本上限（重複要求はリース検証より先に Busy で即拒否）
        let Some(_busy_guard) = BusyGuard::try_acquire(&self.busy) else {
            return Err(MlWorkerError::Busy(
                "ほかの ML 処理が実行中です。完了するか中止してからやり直してください".into(),
            ));
        };

        // 推論中はモデル削除／置換を排他するため、子プロセス完了までリースを保持し続ける（初回 SHA-256 検証中も中止即応）
        let model_lease = ml_models
            .acquire_inference_lease_cancellable(MlModelId::Lama, Some(mon))
            .map_err(|e| map_model_lease_error(MlModelId::Lama, e))?;
        if mon.canceled() {
            return Err(MlWorkerError::Canceled);
        }

        let (work_dir, _dir_guard) = self.create_work_dir(&staging_dir)?;
        let input_path = work_dir.join("input.raw");
        let mask_path = work_dir.join("mask.raw");
        let output_path = work_dir.join("output.png");
        let input_path_str = input_path
            .to_str()
            .ok_or_else(|| MlWorkerError::Invalid("一時入力パスが UTF-8 で表せません".into()))?
            .to_string();
        let mask_path_str = mask_path
            .to_str()
            .ok_or_else(|| MlWorkerError::Invalid("一時マスクパスが UTF-8 で表せません".into()))?
            .to_string();
        let output_path_str = output_path
            .to_str()
            .ok_or_else(|| MlWorkerError::Invalid("一時出力パスが UTF-8 で表せません".into()))?
            .to_string();
        let model_dir_str = model_lease
            .model_dir()
            .to_str()
            .ok_or_else(|| MlWorkerError::Invalid("モデルパスが UTF-8 で表せません".into()))?
            .to_string();

        write_private_file(&input_path, &rgba_straight)?;
        write_private_file(&mask_path, &mask_gray8)?;
        // 子プロセス起動前に親側の画像・マスクバッファを即解放する
        drop(rgba_straight);
        drop(mask_gray8);

        if mon.canceled() {
            return Err(MlWorkerError::Canceled);
        }

        let head = RequestHead {
            protocol: PROTOCOL_VERSION,
            stamp: self.stamp.clone(),
            generator: generator.as_str().to_string(),
            params: serde_json::json!({}),
            width,
            height,
            color_space,
            input_path: input_path_str,
            output_path: output_path_str,
            deadline_ms: u64::try_from(self.deadline.as_millis()).unwrap_or(u64::MAX),
            output_kind: MlOutputKind::PatchRgba8,
            model_dir: Some(model_dir_str),
            mask_path: Some(mask_path_str),
            embedding_dir: None,
        };
        let reply = self.execute_worker(&head, mon)?;

        match reply.status {
            ReplyStatus::Empty => Ok(MlPatchOutcome::Empty),
            ReplyStatus::Error => Err(map_wire_error(reply, Some(MlModelId::Lama))),
            ReplyStatus::Ok => {
                if reply.output_kind != MlOutputKind::PatchRgba8 {
                    return Err(MlWorkerError::Failed(format!(
                        "ML ワーカーの出力種別 {:?} が期待（PatchRgba8）と一致しません",
                        reply.output_kind
                    )));
                }
                let Some(bbox) = reply.bbox else {
                    return Err(MlWorkerError::Failed(
                        "PatchRgba8 応答に必須の bbox がありません".into(),
                    ));
                };
                validate_patch_bbox(bbox, width, height).map_err(MlWorkerError::Failed)?;
                if reply.width != bbox[2] || reply.height != bbox[3] {
                    return Err(MlWorkerError::Failed(format!(
                        "修復パッチ寸法 {}×{} が bbox [{}×{}] と一致しません",
                        reply.width, reply.height, bbox[2], bbox[3]
                    )));
                }
                if reply.non_zero_pixels == 0 {
                    return Ok(MlPatchOutcome::Empty);
                }
                let png_bytes = read_validated_output_png(
                    &output_path,
                    MAX_PATCH_OUTPUT_PNG_BYTES,
                    "修復パッチ",
                )?;
                verify_output_png_shape(
                    &png_bytes,
                    reply.width,
                    reply.height,
                    PixelFormat::Rgba8,
                    reply.non_zero_pixels,
                    "修復パッチ",
                )?;
                Ok(MlPatchOutcome::Generated(MlGeneratedPatch {
                    png_bytes,
                    bbox,
                    width: reply.width,
                    height: reply.height,
                    non_zero_pixels: reply.non_zero_pixels,
                    os_version: reply.os_version,
                    compute_device: reply.compute_device,
                    elapsed_ms: reply.elapsed_ms,
                }))
            }
        }
    }

    fn sam_encode(
        &self,
        req: MlSamEncodeRequest,
        mon: &dyn Monitor,
    ) -> Result<MlSamEncodeOutcome, MlWorkerError> {
        let MlSamEncodeRequest {
            color_space,
            width,
            height,
            rgba_straight,
            cache_key,
            staging_dir,
        } = req;
        if mon.canceled() {
            return Err(MlWorkerError::Canceled);
        }
        let pixels = validate_dims(width, height)?;
        let expected_rgba = usize::try_from(pixels.saturating_mul(4))
            .map_err(|_| MlWorkerError::Invalid("入力画像サイズが扱えません".into()))?;
        if rgba_straight.len() != expected_rgba {
            return Err(MlWorkerError::Invalid(format!(
                "入力 Rgba8 バイト長が寸法と一致しません（期待 {expected_rgba}、実測 {}）",
                rgba_straight.len()
            )));
        }
        if !sam2::is_valid_cache_key(&cache_key) {
            return Err(MlWorkerError::Invalid(
                "SAM 2.1 埋め込みキャッシュキーが不正です".into(),
            ));
        }
        let Some(ml_models) = self.ml_models.as_ref() else {
            return Err(MlWorkerError::Unsupported(
                "Core ML モデル管理主体が構成されていないためクリック選択を実行できません".into(),
            ));
        };

        let Some(_busy_guard) = BusyGuard::try_acquire(&self.busy) else {
            return Err(MlWorkerError::Busy(
                "ほかの ML 処理が実行中です。完了するか中止してからやり直してください".into(),
            ));
        };

        let model_lease = ml_models
            .acquire_inference_lease_cancellable(MlModelId::Sam2, Some(mon))
            .map_err(|e| map_model_lease_error(MlModelId::Sam2, e))?;
        if mon.canceled() {
            return Err(MlWorkerError::Canceled);
        }

        let (work_dir, _work_guard) = self.create_work_dir(&staging_dir)?;
        let input_path = work_dir.join("input.raw");
        let input_path_str = input_path
            .to_str()
            .ok_or_else(|| MlWorkerError::Invalid("一時入力パスが UTF-8 で表せません".into()))?
            .to_string();

        let staging_abs = std::path::absolute(&staging_dir)?;
        let cache_root = sam2::embedding_cache_root(&staging_abs);
        match fs::symlink_metadata(&cache_root) {
            Ok(meta) => {
                if !meta.file_type().is_dir() {
                    return Err(MlWorkerError::Failed(
                        "SAM 2.1 キャッシュルートが通常ディレクトリではありません".into(),
                    ));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&cache_root)?;
                if !fs::symlink_metadata(&cache_root).is_ok_and(|m| m.file_type().is_dir()) {
                    return Err(MlWorkerError::Failed(
                        "SAM 2.1 キャッシュルートが通常ディレクトリではありません".into(),
                    ));
                }
            }
            Err(err) => return Err(err.into()),
        }
        let tmp_seq = WORK_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_emb_dir = cache_root.join(format!(".tmp-{}-{tmp_seq}", std::process::id()));
        DirBuilder::new().mode(0o700).create(&tmp_emb_dir)?;
        let mut tmp_emb_guard = TempDirGuard::new(tmp_emb_dir.clone());
        let tmp_emb_str = tmp_emb_dir
            .to_str()
            .ok_or_else(|| MlWorkerError::Invalid("埋め込み一時パスが UTF-8 で表せません".into()))?
            .to_string();
        let model_dir_str = model_lease
            .model_dir()
            .to_str()
            .ok_or_else(|| MlWorkerError::Invalid("モデルパスが UTF-8 で表せません".into()))?
            .to_string();

        write_private_file(&input_path, &rgba_straight)?;
        // 子プロセス起動前に親側の画像バッファを即解放する
        drop(rgba_straight);

        if mon.canceled() {
            return Err(MlWorkerError::Canceled);
        }

        let head = RequestHead {
            protocol: PROTOCOL_VERSION,
            stamp: self.stamp.clone(),
            generator: MlGenerator::Sam2.as_str().to_string(),
            params: serde_json::json!({}),
            width,
            height,
            color_space,
            input_path: input_path_str,
            output_path: String::new(),
            deadline_ms: u64::try_from(self.deadline.as_millis()).unwrap_or(u64::MAX),
            output_kind: MlOutputKind::Embedding,
            model_dir: Some(model_dir_str),
            mask_path: None,
            embedding_dir: Some(tmp_emb_str),
        };
        let reply = self.execute_worker(&head, mon)?;

        match reply.status {
            ReplyStatus::Error => Err(map_wire_error(reply, Some(MlModelId::Sam2))),
            ReplyStatus::Empty => Err(MlWorkerError::Failed(
                "SAM 2.1 エンコードが予期しない Empty 応答を返しました".into(),
            )),
            ReplyStatus::Ok => {
                if reply.output_kind != MlOutputKind::Embedding {
                    return Err(MlWorkerError::Failed(format!(
                        "ML ワーカーの出力種別 {:?} が期待（Embedding）と一致しません",
                        reply.output_kind
                    )));
                }
                let final_dir =
                    sam2::publish_embedding_atomic(&cache_root, &tmp_emb_dir, &cache_key)
                        .map_err(MlWorkerError::Failed)?;
                tmp_emb_guard.disarm();
                Ok(MlSamEncodeOutcome {
                    embedding_dir: final_dir,
                    os_version: reply.os_version,
                    compute_device: reply.compute_device,
                    elapsed_ms: reply.elapsed_ms,
                })
            }
        }
    }

    fn sam_decode(
        &self,
        req: MlSamDecodeRequest,
        mon: &dyn Monitor,
    ) -> Result<MlMaskOutcome, MlWorkerError> {
        let MlSamDecodeRequest {
            width,
            height,
            points,
            embedding_dir,
            staging_dir,
        } = req;
        if mon.canceled() {
            return Err(MlWorkerError::Canceled);
        }
        let _pixels = validate_dims(width, height)?;
        sam2::validate_sam_points(&points, width, height).map_err(MlWorkerError::Invalid)?;
        let Some(ml_models) = self.ml_models.as_ref() else {
            return Err(MlWorkerError::Unsupported(
                "Core ML モデル管理主体が構成されていないためクリック選択を実行できません".into(),
            ));
        };

        let Some(_busy_guard) = BusyGuard::try_acquire(&self.busy) else {
            return Err(MlWorkerError::Busy(
                "ほかの ML 処理が実行中です。完了するか中止してからやり直してください".into(),
            ));
        };

        let model_lease = ml_models
            .acquire_inference_lease_cancellable(MlModelId::Sam2, Some(mon))
            .map_err(|e| map_model_lease_error(MlModelId::Sam2, e))?;
        if mon.canceled() {
            return Err(MlWorkerError::Canceled);
        }

        let emb_abs = std::path::absolute(&embedding_dir)?;
        let emb_meta = fs::symlink_metadata(&emb_abs).map_err(|e| {
            MlWorkerError::Invalid(format!("埋め込みキャッシュが見つかりません: {e}"))
        })?;
        if !emb_meta.file_type().is_dir() {
            return Err(MlWorkerError::Invalid(
                "埋め込みキャッシュパスが通常ディレクトリではありません".into(),
            ));
        }

        // Stage 2 デコードは `input.raw` を一切書かず、`output.png` のみを受け取る
        let (work_dir, _dir_guard) = self.create_work_dir(&staging_dir)?;
        let output_path = work_dir.join("output.png");
        let output_path_str = output_path
            .to_str()
            .ok_or_else(|| MlWorkerError::Invalid("一時出力パスが UTF-8 で表せません".into()))?
            .to_string();
        let emb_dir_str = emb_abs
            .to_str()
            .ok_or_else(|| {
                MlWorkerError::Invalid("埋め込みディレクトリが UTF-8 で表せません".into())
            })?
            .to_string();
        let model_dir_str = model_lease
            .model_dir()
            .to_str()
            .ok_or_else(|| MlWorkerError::Invalid("モデルパスが UTF-8 で表せません".into()))?
            .to_string();

        if mon.canceled() {
            return Err(MlWorkerError::Canceled);
        }

        let head = RequestHead {
            protocol: PROTOCOL_VERSION,
            stamp: self.stamp.clone(),
            generator: MlGenerator::Sam2.as_str().to_string(),
            params: sam2::encode_decode_wire_params(&points),
            width,
            height,
            color_space: super::MlColorSpace::Srgb,
            input_path: String::new(),
            output_path: output_path_str,
            deadline_ms: u64::try_from(self.deadline.as_millis()).unwrap_or(u64::MAX),
            output_kind: MlOutputKind::MaskGray8,
            model_dir: Some(model_dir_str),
            mask_path: None,
            embedding_dir: Some(emb_dir_str),
        };
        let reply = self.execute_worker(&head, mon)?;

        match reply.status {
            ReplyStatus::Empty => Ok(MlMaskOutcome::Empty),
            ReplyStatus::Error => Err(map_wire_error(reply, Some(MlModelId::Sam2))),
            ReplyStatus::Ok => {
                if reply.output_kind != MlOutputKind::MaskGray8 {
                    return Err(MlWorkerError::Failed(format!(
                        "ML ワーカーの出力種別 {:?} が期待（MaskGray8）と一致しません",
                        reply.output_kind
                    )));
                }
                if reply.bbox.is_some() {
                    return Err(MlWorkerError::Failed(
                        "MaskGray8 応答に予期しない bbox が含まれています".into(),
                    ));
                }
                if reply.width != width || reply.height != height {
                    return Err(MlWorkerError::Failed(format!(
                        "ML ワーカーの出力寸法 {}×{} が入力 {width}×{height} と一致しません",
                        reply.width, reply.height
                    )));
                }
                if reply.non_zero_pixels == 0 {
                    return Ok(MlMaskOutcome::Empty);
                }
                let png_bytes =
                    read_validated_output_png(&output_path, MAX_MASK_OUTPUT_PNG_BYTES, "マスク")?;
                verify_output_png_shape(
                    &png_bytes,
                    reply.width,
                    reply.height,
                    PixelFormat::Gray8,
                    reply.non_zero_pixels,
                    "マスク",
                )?;
                Ok(MlMaskOutcome::Generated(MlGeneratedMask {
                    png_bytes,
                    width: reply.width,
                    height: reply.height,
                    non_zero_pixels: reply.non_zero_pixels,
                    os_version: reply.os_version,
                    compute_device: reply.compute_device,
                    elapsed_ms: reply.elapsed_ms,
                }))
            }
        }
    }
}

/// 子が確保失敗で abort したか。
fn ran_out_of_memory(outcome: &RunOutcome) -> bool {
    outcome
        .stderr_head
        .iter()
        .any(|l| l.starts_with("memory allocation of ") && l.ends_with(" bytes failed"))
}

/// 異常終了の説明。
fn crashed(outcome: &RunOutcome) -> String {
    let status: ExitStatus = outcome.status;
    let mut why = match (status.signal(), status.code()) {
        (Some(sig), _) => format!("シグナル {sig}"),
        (None, Some(code)) => format!("終了コード {code}"),
        (None, None) => status.to_string(),
    };
    if let Some(line) = outcome.stderr_head.first() {
        why.push_str(": ");
        why.push_str(line);
    }
    why
}
