//! OS 非依存の ML テスト用働き手バイナリ（M26 段 2・E91）。
//!
//! Linux CI・macOS 共通で `crates/kura-core/tests/ml_worker.rs` から本物の子プロセスとして起動し、
//! 正常推論（前景等倍・人物半解像度→純整数双線形リサイズ）・未検出・実行中 `SIGKILL` 中止・
//! タイムアウト・異常終了・破損応答・ビルド印不一致・`AllocMeter` 超過のすべてを検証する。
//! アプリ本番（`src-tauri`）および `kura-devtools` では `kura_mac::VisionMlBackend` を渡して動かす。

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::Write;
use std::process::ExitCode;
use std::time::Duration;

use kura_core::ml_worker::{
    self, AllocMeter, MlBackend, MlBackendError, MlBackendMeta, MlColorSpace, MlGenerator, RawMask,
    RawPatch, WORKER_ARG, inpaint,
};

/// 確保の量を数える `System`（`kura-svg-worker` と同型）。
struct MeteredSystem {
    meter: AllocMeter,
}

#[global_allocator]
static ALLOC: MeteredSystem = MeteredSystem {
    meter: AllocMeter::new(),
};

// SAFETY: 確保・解放はすべて `System` に同じ引数で任せ、その前後で `AllocMeter` へ加減算する。
// 上限超過時は `System` を呼ばずヌルを返す（`GlobalAlloc` の契約どおりの失敗）。
unsafe impl GlobalAlloc for MeteredSystem {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if !self.meter.charge(layout.size()) {
            return std::ptr::null_mut();
        }
        // SAFETY: 呼び手の約束（非ゼロ Layout）をそのまま渡す
        let p = unsafe { System.alloc(layout) };
        if p.is_null() {
            self.meter.refund(layout.size());
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if !self.meter.charge(layout.size()) {
            return std::ptr::null_mut();
        }
        // SAFETY: 同上
        let p = unsafe { System.alloc_zeroed(layout) };
        if p.is_null() {
            self.meter.refund(layout.size());
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: 同じ Layout で確保した領域
        unsafe { System.dealloc(ptr, layout) };
        self.meter.refund(layout.size());
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if !self.meter.charge(new_size) {
            return std::ptr::null_mut();
        }
        // SAFETY: 呼び手の約束をそのまま渡す
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if p.is_null() {
            self.meter.refund(new_size);
        } else {
            self.meter.refund(layout.size());
        }
        p
    }
}

/// テスト用の異常注入モード（`--fault=...` 引数で指定）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FaultMode {
    None,
    Empty,
    Sleep,
    Crash,
    Corrupt,
    WrongStamp,
    AllocBomb,
    BadBbox,
    BadPngDims,
}

/// 決定的合成マスクを返す OS 非依存テスト用バックエンド。
struct SyntheticMlBackend {
    fault: FaultMode,
}

impl MlBackend for SyntheticMlBackend {
    fn env_meta(&self) -> MlBackendMeta {
        MlBackendMeta {
            os_version: "test-os 1.0".into(),
            compute_device: "synthetic-cpu".into(),
        }
    }

    fn run(
        &self,
        generator: MlGenerator,
        _color_space: MlColorSpace,
        rgba: &[u8],
        width: u32,
        height: u32,
    ) -> Result<Option<RawMask>, MlBackendError> {
        match self.fault {
            FaultMode::Empty => return Ok(None),
            FaultMode::Sleep => {
                std::thread::sleep(Duration::from_secs(15));
                return Ok(None);
            }
            FaultMode::Crash => {
                std::process::abort();
            }
            FaultMode::AllocBomb => {
                // `AllocMeter` 上限（約 64 MiB）を確実に超過する `try_reserve` 要求
                let mut huge: Vec<u8> = Vec::new();
                huge.try_reserve_exact(256 << 20)
                    .map_err(|e| MlBackendError::Failed(format!("確保失敗: {e}")))?;
                return Ok(None);
            }
            FaultMode::None
            | FaultMode::Corrupt
            | FaultMode::WrongStamp
            | FaultMode::BadBbox
            | FaultMode::BadPngDims => {}
        }

        // 入力の赤チャンネルが 128 以上の画素を被写体として決定的マスクを生成する。
        // 全画素が暗い（R < 128）ときは未検出（None）を返す。
        match generator {
            MlGenerator::Foreground => {
                let mut out = vec![0u8; (width as usize).saturating_mul(height as usize)];
                let mut any = false;
                for (i, px) in out.iter_mut().enumerate() {
                    let r = rgba[i * 4];
                    if r >= 128 {
                        *px = r;
                        any = true;
                    }
                }
                if !any {
                    Ok(None)
                } else {
                    Ok(Some(RawMask {
                        width,
                        height,
                        pixels: out,
                    }))
                }
            }
            MlGenerator::Person => {
                // 人物セグメンテーションと同じく低解像度（1/2 寸法）で返し、子の純整数双線形リサイズを経由させる
                let mw = (width / 2).max(1);
                let mh = (height / 2).max(1);
                let mut out = vec![0u8; (mw as usize).saturating_mul(mh as usize)];
                let mut any = false;
                for y in 0..mh {
                    for x in 0..mw {
                        let sx = (x * 2).min(width - 1);
                        let sy = (y * 2).min(height - 1);
                        let off = ((sy * width + sx) * 4) as usize;
                        let r = rgba[off];
                        if r >= 128 {
                            out[(y * mw + x) as usize] = 255;
                            any = true;
                        }
                    }
                }
                if !any {
                    Ok(None)
                } else {
                    Ok(Some(RawMask {
                        width: mw,
                        height: mh,
                        pixels: out,
                    }))
                }
            }
            MlGenerator::Lama | MlGenerator::Sam2 | MlGenerator::BiRefNet => {
                Err(MlBackendError::Unsupported(format!(
                    "Core ML 生成器 {} はテスト働き手で未対応です",
                    generator.as_str()
                )))
            }
        }
    }

    fn env_meta_for(&self, generator: MlGenerator) -> MlBackendMeta {
        match generator {
            MlGenerator::Lama => MlBackendMeta {
                os_version: "test-os 1.0".into(),
                compute_device: "synthetic-lama".into(),
            },
            _ => self.env_meta(),
        }
    }

    fn run_patch(
        &self,
        generator: MlGenerator,
        _color_space: MlColorSpace,
        rgba_straight: &[u8],
        mask_gray8: &[u8],
        width: u32,
        height: u32,
        _model_dir: &std::path::Path,
    ) -> Result<Option<RawPatch>, MlBackendError> {
        if generator != MlGenerator::Lama {
            return Err(MlBackendError::Unsupported(format!(
                "生成器 {} はパッチ生成に対応していません",
                generator.as_str()
            )));
        }
        match self.fault {
            FaultMode::Empty => return Ok(None),
            FaultMode::Sleep => {
                std::thread::sleep(Duration::from_secs(15));
                return Ok(None);
            }
            FaultMode::Crash => std::process::abort(),
            FaultMode::AllocBomb => {
                let mut huge: Vec<u8> = Vec::new();
                huge.try_reserve_exact(256 << 20)
                    .map_err(|e| MlBackendError::Failed(format!("確保失敗: {e}")))?;
                return Ok(None);
            }
            FaultMode::BadBbox => {
                return Ok(Some(RawPatch {
                    bbox: [width, height, 4, 4],
                    rgba_straight: vec![255u8; 4 * 4 * 4],
                }));
            }
            FaultMode::None
            | FaultMode::Corrupt
            | FaultMode::WrongStamp
            | FaultMode::BadPngDims => {}
        }

        let Some(bbox) = inpaint::compute_inpaint_bbox(mask_gray8, width, height) else {
            return Ok(None);
        };
        let [bx, by, bw, bh] = bbox;
        let w_usize = width as usize;

        // bbox 内の非マスク画素の平均 RGB でマスク部を決定的に埋める
        let (mut sum_r, mut sum_g, mut sum_b, mut count) = (0u64, 0u64, 0u64, 0u64);
        for ly in 0..bh {
            for lx in 0..bw {
                let idx = (by as usize + ly as usize) * w_usize + (bx as usize + lx as usize);
                if mask_gray8[idx] == 0 {
                    let off = idx * 4;
                    if rgba_straight[off + 3] > 0 {
                        sum_r += u64::from(rgba_straight[off]);
                        sum_g += u64::from(rgba_straight[off + 1]);
                        sum_b += u64::from(rgba_straight[off + 2]);
                        count += 1;
                    }
                }
            }
        }
        let avg = match count {
            0 => [128, 128, 128],
            n => [
                ((sum_r + n / 2) / n) as u8,
                ((sum_g + n / 2) / n) as u8,
                ((sum_b + n / 2) / n) as u8,
            ],
        };

        let mut out = vec![0u8; (bw as usize) * (bh as usize) * 4];
        for ly in 0..bh {
            for lx in 0..bw {
                let idx = (by as usize + ly as usize) * w_usize + (bx as usize + lx as usize);
                let a = mask_gray8[idx];
                if a == 0 {
                    continue;
                }
                let dst = ((ly as usize) * (bw as usize) + (lx as usize)) * 4;
                out[dst] = avg[0];
                out[dst + 1] = avg[1];
                out[dst + 2] = avg[2];
                out[dst + 3] = a;
            }
        }
        Ok(Some(RawPatch {
            bbox,
            rgba_straight: out,
        }))
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) != Some(WORKER_ARG) {
        return ExitCode::from(64);
    }
    let fault = match args.get(1).map(String::as_str) {
        None => FaultMode::None,
        Some("--fault=empty") => FaultMode::Empty,
        Some("--fault=sleep") => FaultMode::Sleep,
        Some("--fault=crash") => FaultMode::Crash,
        Some("--fault=corrupt") => FaultMode::Corrupt,
        Some("--fault=wrong-stamp") => FaultMode::WrongStamp,
        Some("--fault=alloc-bomb") => FaultMode::AllocBomb,
        Some("--fault=bad-bbox") => FaultMode::BadBbox,
        Some("--fault=bad-png-dims") => FaultMode::BadPngDims,
        Some(_) => return ExitCode::from(64),
    };
    if fault == FaultMode::BadPngDims {
        let mut stdin = std::io::stdin().lock();
        let req = match ml_worker::wire::read_request(&mut stdin, &ml_worker::build_stamp()) {
            Ok(r) => r,
            Err(_) => return ExitCode::from(65),
        };
        let px = match kura_engine::value::Raster::from_rows(
            1,
            1,
            kura_engine::value::PixelFormat::Rgba8,
            None,
            &[10u8, 20, 30, 255],
        ) {
            Ok(r) => r,
            Err(_) => return ExitCode::from(66),
        };
        let val = kura_engine::Value::Image(std::sync::Arc::new(kura_engine::value::Image {
            px,
            meta: kura_engine::value::ImageMeta::default(),
        }));
        let png = match kura_engine::codec::CodecSet::pinned().encode_bytes(
            &val,
            "png",
            &serde_json::json!({}),
            &kura_engine::monitor::NoMonitor,
        ) {
            Ok((b, _)) => b,
            Err(_) => return ExitCode::from(67),
        };
        if std::fs::write(&req.output_path, &png).is_err() {
            return ExitCode::from(68);
        }
        let bw = req.width.clamp(1, 8);
        let bh = req.height.clamp(1, 8);
        let reply = ml_worker::wire::ReplyHead {
            stamp: ml_worker::build_stamp(),
            status: ml_worker::wire::ReplyStatus::Ok,
            width: bw,
            height: bh,
            non_zero_pixels: 1,
            os_version: "test-os 1.0".into(),
            compute_device: "synthetic-lama".into(),
            elapsed_ms: 1,
            output_kind: ml_worker::wire::MlOutputKind::PatchRgba8,
            bbox: Some([0, 0, bw, bh]),
            model_corrupt: None,
            error_code: None,
            message: None,
        };
        let mut stdout = std::io::stdout().lock();
        if ml_worker::wire::write_reply(&mut stdout, &reply).is_err() {
            return ExitCode::from(69);
        }
        let _ = stdout.flush();
        return ExitCode::SUCCESS;
    }
    if fault == FaultMode::Corrupt {
        // 要求を受け取るふりをして壊れたバイト列を標準出力へ書いて終了する
        let _ = std::io::stdout().write_all(b"KURAMLW<\x05\x00\x00\x00{bad!");
        let _ = std::io::stdout().flush();
        return ExitCode::SUCCESS;
    }
    let backend = SyntheticMlBackend { fault };
    if fault == FaultMode::WrongStamp {
        return ml_worker::serve_with_stamp(
            &backend,
            r#"{"protocol":2,"core":"0.0.0-foreign"}"#,
            &ALLOC.meter,
        );
    }
    ml_worker::serve(&backend, &ALLOC.meter)
}
