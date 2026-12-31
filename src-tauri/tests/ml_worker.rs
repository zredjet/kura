//! アプリの実行ファイル（`main.rs`）が ML マスク生成のワーカーとして動く（M26 段 2・E91）：
//! `--kura-ml-worker` で起動すると Tauri を始めずに `kura_mac::VisionMlBackend` で推論し、
//! 決定的 `Gray8` PNG（macOS）または `Unsupported`（macOS 以外）を返す。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::Duration;

#[cfg(target_os = "macos")]
use kura_core::ml_worker::MlMaskOutcome;
use kura_core::ml_worker::{
    MlColorSpace, MlGenerator, MlMaskProvider, MlMaskRequest, MlWorkerError, ProcessMlMaskProvider,
    WORKER_ARG, WorkerCommand,
};
use kura_engine::NoMonitor;
#[cfg(target_os = "macos")]
use kura_engine::{
    Limits,
    codec::CodecSet,
    doc::DecodeOptions,
    value::{PixelFormat, Value},
};

/// 暗い背景の上に明るい陰影球体を描いた乗算済み `Rgba8` 画像（前景被写体テスト用）。
fn shaded_sphere_rgba(w: u32, h: u32) -> Vec<u8> {
    let mut img = vec![0u8; (w * h * 4) as usize];
    let (cx, cy, rad) = (f64::from(w) * 0.5, f64::from(h) * 0.5, f64::from(h) * 0.25);
    for y in 0..h {
        for x in 0..w {
            let off = ((y * w + x) * 4) as usize;
            let dx = f64::from(x) - cx;
            let dy = f64::from(y) - cy;
            let d2 = dx * dx + dy * dy;
            let (r, g, b) = if d2 <= rad * rad {
                let z = (rad * rad - d2).sqrt() / rad;
                let lx = (-0.4 * (dx / rad) - 0.5 * (dy / rad) + 0.75 * z).clamp(0.15, 1.0);
                ((245.0 * lx) as u8, (120.0 * lx) as u8, (55.0 * lx) as u8)
            } else {
                let t = f64::from(y) / f64::from(h);
                (
                    (24.0 + 18.0 * t) as u8,
                    (32.0 + 22.0 * t) as u8,
                    (44.0 + 26.0 * t) as u8,
                )
            };
            img[off] = r;
            img[off + 1] = g;
            img[off + 2] = b;
            img[off + 3] = 255;
        }
    }
    img
}

#[test]
fn the_app_binary_serves_ml_worker_without_starting_tauri() {
    let dir = tempfile::tempdir().unwrap();
    let staging = dir.path().join("staging");
    let worker = || WorkerCommand::new(env!("CARGO_BIN_EXE_kura-app"), [WORKER_ARG]);
    // 初回の実行ファイル起動・Vision 初期化で時間切れにしないよう余裕を取る
    let provider = ProcessMlMaskProvider::new(worker()).with_deadline(Duration::from_secs(120));

    let (w, h) = (512u32, 384u32);
    let sphere = shaded_sphere_rgba(w, h);
    let req = MlMaskRequest {
        generator: MlGenerator::Foreground,
        color_space: MlColorSpace::DisplayP3,
        width: w,
        height: h,
        rgba_premultiplied: sphere,
        staging_dir: staging.clone(),
    };

    #[cfg(target_os = "macos")]
    {
        let MlMaskOutcome::Generated(gen_mask) = provider.generate_mask(req, &NoMonitor).unwrap()
        else {
            panic!("macOS Apple Vision が明瞭な前景球体を検出するはず");
        };
        assert_eq!((gen_mask.width, gen_mask.height), (w, h));
        assert!(gen_mask.non_zero_pixels > 0);
        assert!(gen_mask.os_version.starts_with("macOS "));
        assert_eq!(gen_mask.compute_device, "Apple Vision");

        // エンジン固定デコーダで Gray8 復号できること
        let (val, _) = CodecSet::pinned()
            .decode(
                &mut std::io::Cursor::new(gen_mask.png_bytes.as_slice()),
                "png",
                &DecodeOptions::default(),
                &Limits::default(),
                &NoMonitor,
            )
            .unwrap();
        let Value::Image(img) = val else {
            panic!("image expected");
        };
        assert_eq!(img.px.format(), PixelFormat::Gray8);
        assert_eq!((img.px.width(), img.px.height()), (w, h));

        // 一様単色画像は未検出（Empty）
        let solid_req = MlMaskRequest {
            generator: MlGenerator::Foreground,
            color_space: MlColorSpace::Srgb,
            width: 128,
            height: 128,
            rgba_premultiplied: vec![128u8; 128 * 128 * 4],
            staging_dir: staging.clone(),
        };
        assert_eq!(
            provider.generate_mask(solid_req, &NoMonitor).unwrap(),
            MlMaskOutcome::Empty
        );
    }

    #[cfg(not(target_os = "macos"))]
    {
        let err = provider.generate_mask(req, &NoMonitor).unwrap_err();
        assert!(matches!(err, MlWorkerError::Unsupported(_)), "{err:?}");
    }

    // ビルド識別子の不一致は別ビルドとして Unavailable で拒否される
    let foreign = ProcessMlMaskProvider::new(worker())
        .with_deadline(Duration::from_secs(120))
        .with_stamp("foreign-stamp");
    let foreign_req = MlMaskRequest {
        generator: MlGenerator::Foreground,
        color_space: MlColorSpace::Srgb,
        width: 16,
        height: 16,
        rgba_premultiplied: vec![128u8; 16 * 16 * 4],
        staging_dir: staging.clone(),
    };
    let err = foreign.generate_mask(foreign_req, &NoMonitor).unwrap_err();
    assert!(matches!(err, MlWorkerError::Unavailable(_)), "{err:?}");

    // 全呼び出し後に staging/ の ml-* 残骸が 0 件であること
    assert_eq!(std::fs::read_dir(&staging).unwrap().count(), 0);
}
