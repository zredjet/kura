//! 別プロセス ML 働き手（親の側）：
//! - 同時実行上限 1 本（実行中の重複要求は `MlWorkerError::Busy` で即拒否）。
//! - `staging/ml-<pid>-<seq>/`（パーミッション `0700`・RAII [`TempDirGuard`] による確実削除）へ
//!   `input.raw`（乗算済み `Rgba8`）を書き出してから `tools::run_binary_kill` で子を起動する。
//! - 中止（`mon.canceled()`）・時間上限（既定 30 秒）時にプロセスグループごと即 `SIGKILL`＋`wait()` 回収する。
//! - 出力 `output.png` のビルド印・寸法・通常ファイル性・バイト長上限を検証してから返す。

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use kura_engine::Monitor;

use super::wire::{
    self, MAX_DIM, MAX_PIXELS, MlOutputKind, PROTOCOL_VERSION, ReplyError, ReplyReader,
    ReplyStatus, RequestHead, WireErrorCode,
};
use super::{
    DEFAULT_DEADLINE, MEMORY_LIMIT, MlGeneratedMask, MlMaskOutcome, MlMaskProvider, MlMaskRequest,
    MlWorkerError, SELF_DEADLINE_EXIT, TIME_LIMIT, WORKER_ARG, build_stamp,
};
use crate::codec_ext::svg_worker::WorkerCommand;
use crate::tools::{self, Budget, RunError, RunOutcome, Stopped};

/// 呼び出しごとの一時ディレクトリ連番。
static WORK_SEQ: AtomicU64 = AtomicU64::new(1);

/// 出力 PNG ファイルの絶対上限（64MP 1ch 無圧縮相当 + ヘッダ余裕 128 MiB）。
const MAX_OUTPUT_PNG_BYTES: u64 = 128 << 20;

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
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// 別プロセス `--kura-ml-worker` を起動して ML マスクを生成する [`MlMaskProvider`] 実装。
#[derive(Clone)]
pub struct ProcessMlMaskProvider {
    cmd: WorkerCommand,
    stamp: String,
    deadline: Duration,
    busy: Arc<AtomicBool>,
}

impl std::fmt::Debug for ProcessMlMaskProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessMlMaskProvider")
            .field("cmd", &self.cmd)
            .field("deadline", &self.deadline)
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
        }
    }

    /// 自分の実行ファイルを起動ごとに `resolve` で求めて `--kura-ml-worker` 付きで起動するプロバイダを作る。
    pub fn own_exe(resolve: impl Fn() -> std::io::Result<PathBuf> + Send + Sync + 'static) -> Self {
        Self::new(WorkerCommand::resolved_by(resolve, [WORKER_ARG]))
    }

    /// タイムアウト上限を変更する（既定 30 秒）。
    pub fn with_deadline(mut self, deadline: Duration) -> Self {
        self.deadline = deadline;
        self
    }

    /// テスト用：ビルド印を上書きする（別ビルド検出テスト向け）。
    pub fn with_stamp(mut self, stamp: impl Into<String>) -> Self {
        self.stamp = stamp.into();
        self
    }

    /// 現在 ML 働き手が実行中か。
    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }
}

impl MlMaskProvider for ProcessMlMaskProvider {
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
        let expected_bytes = usize::try_from(pixels.saturating_mul(4))
            .map_err(|_| MlWorkerError::Invalid("入力画像サイズが扱えません".into()))?;
        if rgba_premultiplied.len() != expected_bytes {
            return Err(MlWorkerError::Invalid(format!(
                "入力 Rgba8 バイト長が寸法と一致しません（期待 {expected_bytes}、実測 {}）",
                rgba_premultiplied.len()
            )));
        }

        // 同時実行 1 本上限（重複要求は Busy で即拒否）
        let Some(_busy_guard) = BusyGuard::try_acquire(&self.busy) else {
            return Err(MlWorkerError::Busy(
                "ほかの ML 処理が実行中です。完了するか中止してからやり直してください".into(),
            ));
        };

        let exe = self.cmd.exe().map_err(|e| {
            MlWorkerError::Unavailable(format!("ML 働き手の実行ファイルが分かりません: {e}"))
        })?;

        // `staging/ml-<pid>-<seq>/`（パーミッション 0700）を排他作成し、RAII ガードで確実掃除
        fs::create_dir_all(&staging_dir)?;
        let staging_abs = std::path::absolute(&staging_dir)?;
        let seq = WORK_SEQ.fetch_add(1, Ordering::Relaxed);
        let work_dir = staging_abs.join(format!("ml-{}-{seq}", std::process::id()));
        DirBuilder::new().mode(0o700).create(&work_dir)?;
        let _dir_guard = TempDirGuard {
            path: work_dir.clone(),
        };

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

        {
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&input_path)?;
            f.write_all(&rgba_premultiplied)?;
            f.flush()?;
        }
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
            model_dir: None,
            mask_path: None,
            embedding_dir: None,
        };
        let mut req_frame = Vec::new();
        wire::write_request(&mut req_frame, &head)?;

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
                    "ML 働き手の応答が上限を超えました".into(),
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
                    "ML 働き手の応答が壊れています（{}）",
                    broken.unwrap_or_default()
                )));
            }
            Err(RunError::Stopped(Stopped::Lingering)) => {
                return Err(MlWorkerError::Failed("ML 働き手が終了しません".into()));
            }
            Err(RunError::Spawn(e)) => {
                return Err(MlWorkerError::Unavailable(format!(
                    "{} を起動できません: {e}",
                    exe.display()
                )));
            }
            Err(RunError::Wait(e)) => {
                return Err(MlWorkerError::Failed(format!(
                    "ML 働き手の終了を待てません（{e}）"
                )));
            }
        };

        if !outcome.status.success() {
            if outcome.status.code() == Some(SELF_DEADLINE_EXIT) {
                return Err(MlWorkerError::Timeout(TIME_LIMIT.into()));
            }
            let why = crashed(&outcome);
            if ran_out_of_memory(&outcome) {
                tracing::warn!(exe = %exe.display(), "ML 働き手が確保上限を超えました（{why}）");
                return Err(MlWorkerError::MemoryLimit(MEMORY_LIMIT.into()));
            }
            tracing::warn!(exe = %exe.display(), "ML 働き手が異常終了しました（{why}）");
            return Err(MlWorkerError::Failed(format!(
                "ML 働き手が異常終了しました（{why}）"
            )));
        }

        let reply = match reader.finish() {
            Ok(r) => r,
            Err(ReplyError::Foreign(e)) => {
                return Err(MlWorkerError::Unavailable(format!(
                    "{} は{e}",
                    exe.display()
                )));
            }
            Err(ReplyError::Broken(e)) => {
                return Err(MlWorkerError::Failed(format!(
                    "ML 働き手の応答が壊れています（{e}）"
                )));
            }
        };

        match reply.status {
            ReplyStatus::Empty => Ok(MlMaskOutcome::Empty),
            ReplyStatus::Error => {
                let msg = reply
                    .message
                    .unwrap_or_else(|| "ML 働き手がエラーを返しました".into());
                Err(match reply.error_code {
                    Some(WireErrorCode::Foreign) => MlWorkerError::Unavailable(msg),
                    Some(WireErrorCode::Unsupported) => MlWorkerError::Unsupported(msg),
                    Some(WireErrorCode::Invalid) => MlWorkerError::Invalid(msg),
                    Some(WireErrorCode::MemoryLimit) => MlWorkerError::MemoryLimit(msg),
                    Some(WireErrorCode::Limit) => MlWorkerError::Limit(msg),
                    Some(WireErrorCode::Io) => MlWorkerError::Io(std::io::Error::other(msg)),
                    Some(WireErrorCode::Failed | WireErrorCode::Internal) | None => {
                        MlWorkerError::Failed(msg)
                    }
                })
            }
            ReplyStatus::Ok => {
                if reply.output_kind != MlOutputKind::MaskGray8 {
                    return Err(MlWorkerError::Failed(format!(
                        "ML 働き手の出力種別 {:?} が期待（MaskGray8）と一致しません",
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
                        "ML 働き手の出力寸法 {}×{} が入力 {width}×{height} と一致しません",
                        reply.width, reply.height
                    )));
                }
                if reply.non_zero_pixels == 0 {
                    return Ok(MlMaskOutcome::Empty);
                }
                let meta = fs::symlink_metadata(&output_path).map_err(|e| {
                    MlWorkerError::Failed(format!("出力マスクファイルが見つかりません: {e}"))
                })?;
                if !meta.file_type().is_file() {
                    return Err(MlWorkerError::Failed(
                        "出力マスクファイルが通常ファイルではありません".into(),
                    ));
                }
                if meta.len() == 0 || meta.len() > MAX_OUTPUT_PNG_BYTES {
                    return Err(MlWorkerError::Failed(format!(
                        "出力マスク PNG の大きさ（{} バイト）が範囲外です",
                        meta.len()
                    )));
                }
                // 開いた fd 上でも通常ファイル性・サイズ上限を再検証し、上限 + 1 バイトで打ち切って読む
                let f = fs::File::open(&output_path)?;
                let fmeta = f.metadata()?;
                if !fmeta.file_type().is_file() {
                    return Err(MlWorkerError::Failed(
                        "開いた出力マスクファイルが通常ファイルではありません".into(),
                    ));
                }
                if fmeta.len() == 0 || fmeta.len() > MAX_OUTPUT_PNG_BYTES {
                    return Err(MlWorkerError::Failed(format!(
                        "開いた出力マスク PNG の大きさ（{} バイト）が範囲外です",
                        fmeta.len()
                    )));
                }
                let mut png_bytes = Vec::new();
                f.take(MAX_OUTPUT_PNG_BYTES.saturating_add(1))
                    .read_to_end(&mut png_bytes)?;
                if png_bytes.is_empty() || (png_bytes.len() as u64) > MAX_OUTPUT_PNG_BYTES {
                    return Err(MlWorkerError::Failed(format!(
                        "出力マスク PNG の大きさ（{} バイト）が範囲外です",
                        png_bytes.len()
                    )));
                }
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
