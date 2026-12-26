//! 別プロセス ML 働き手（`--kura-ml-worker`）の実サブプロセス結合テスト（M26 段 2・E91）。
//!
//! Linux CI・macOS 共通で `kura-ml-worker` バイナリを実起動し、正常推論（前景・人物リサイズ）・
//! 未検出・同時実行 1 本 `Busy` 拒否・実行中 `SIGKILL` 中止・タイムアウト・異常終了・破損応答・
//! ビルド印不一致・`AllocMeter` 超過・`staging/ml-*` 掃除および `edit::ml_assets` 連携を検証する。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use kura_core::edit::ml_assets::{self, NewMlAsset};
use kura_core::library::{Library, check_files, clean_staging, ledger};
use kura_core::ml_worker::{
    MlColorSpace, MlGenerator, MlMaskOutcome, MlMaskProvider, MlMaskRequest, MlWorkerError,
    ProcessMlMaskProvider, WORKER_ARG, WorkerCommand,
};
use kura_engine::codec::CodecSet;
use kura_engine::doc::DecodeOptions;
use kura_engine::value::{PixelFormat, Value};
use kura_engine::{Limits, Monitor, NoMonitor};

fn worker_bin() -> &'static str {
    env!("CARGO_BIN_EXE_kura-ml-worker")
}

fn provider_with_args(args: &[&str]) -> ProcessMlMaskProvider {
    ProcessMlMaskProvider::new(WorkerCommand::new(worker_bin(), args.iter().copied()))
}

/// 左半分暗・右半分明の乗算済み `Rgba8` テスト画像。
fn half_bright_rgba(w: u32, h: u32) -> Vec<u8> {
    let mut buf = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let off = ((y * w + x) * 4) as usize;
            let v = if x >= w / 2 { 220u8 } else { 20u8 };
            buf[off] = v;
            buf[off + 1] = v;
            buf[off + 2] = v;
            buf[off + 3] = 255;
        }
    }
    buf
}

/// 途中で中止フラグを立てられるテスト用 `Monitor`。
struct FlagMonitor {
    canceled: Arc<AtomicBool>,
}

impl Monitor for FlagMonitor {
    fn canceled(&self) -> bool {
        self.canceled.load(Ordering::Acquire)
    }

    fn progress(&self, _done: u64, _total: u64) {}
}

/// E91: 前景等倍・人物半解像度リサイズ → 決定的 `Gray8` PNG 出力・2 回実行 1 バイト一致・
/// 台帳登録＋掃除後 `staging/` 空＆`unreferenced == 0`。
#[test]
fn subprocess_foreground_and_person_produce_deterministic_gray8_png_and_clean_staging() {
    let dir = tempfile::tempdir().unwrap();
    let lib = Library::create(&dir.path().join("L")).unwrap();
    let staging = lib.layout().staging_dir();
    let provider = provider_with_args(&[WORKER_ARG]);
    let (w, h) = (32u32, 24u32);
    let rgba = half_bright_rgba(w, h);

    for generator in [MlGenerator::Foreground, MlGenerator::Person] {
        let make_req = || MlMaskRequest {
            generator,
            color_space: MlColorSpace::DisplayP3,
            width: w,
            height: h,
            rgba_premultiplied: rgba.clone(),
            staging_dir: staging.clone(),
        };
        let MlMaskOutcome::Generated(a) = provider.generate_mask(make_req(), &NoMonitor).unwrap()
        else {
            panic!("expected generated mask for {generator:?}");
        };
        let MlMaskOutcome::Generated(b) = provider.generate_mask(make_req(), &NoMonitor).unwrap()
        else {
            panic!("expected generated mask on 2nd run for {generator:?}");
        };
        // 決定的 png-kura-enc/1 による 1 バイト完全一致
        assert_eq!(a.png_bytes, b.png_bytes);
        assert_eq!((a.width, a.height), (w, h));
        assert!(a.non_zero_pixels > 0);
        assert_eq!(a.os_version, "test-os 1.0");
        assert_eq!(a.compute_device, "synthetic-cpu");

        // エンジン固定デコーダで Gray8 復号できること
        let (val, _) = CodecSet::pinned()
            .decode(
                &mut std::io::Cursor::new(a.png_bytes.as_slice()),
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

        // 台帳登録 → 掃除で 0 件へ戻る
        let hit = ml_assets::register_png(
            &lib,
            &a.png_bytes,
            &NewMlAsset {
                generator: generator.as_str(),
                params_json: "{}",
                input_digest: [0x33u8; 32],
                input_key: [0x44u8; 32],
                os_version: &a.os_version,
                compute_device: &a.compute_device,
            },
        )
        .unwrap();
        drop(hit);
    }

    // staging/ 配下に ml-* 一時フォルダが残っていないこと
    let leftover: Vec<_> = std::fs::read_dir(&staging)
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert!(
        leftover.is_empty(),
        "staging に残骸があります: {leftover:?}"
    );

    let rep = ml_assets::sweep_unreferenced(&lib).unwrap();
    assert_eq!(rep.removed_rows, 2);
    assert_eq!(lib.db().read(ledger::unreferenced).unwrap(), 0);
    assert_eq!(
        lib.db().read(ml_assets::unreferenced_asset_count).unwrap(),
        0
    );
    assert_eq!(check_files(lib.db(), lib.layout()).unwrap(), (0, 0));
}

/// E91: 未検出（Empty）はエラーにならず、staging 残骸も残さない。
#[test]
fn subprocess_empty_returns_empty_and_leaves_no_staging() {
    let dir = tempfile::tempdir().unwrap();
    let staging = dir.path().join("staging");
    let provider = provider_with_args(&[WORKER_ARG, "--fault=empty"]);
    let rgba = half_bright_rgba(16, 16);
    let req = MlMaskRequest {
        generator: MlGenerator::Foreground,
        color_space: MlColorSpace::Srgb,
        width: 16,
        height: 16,
        rgba_premultiplied: rgba,
        staging_dir: staging.clone(),
    };
    let out = provider.generate_mask(req, &NoMonitor).unwrap();
    assert_eq!(out, MlMaskOutcome::Empty);
    assert_eq!(std::fs::read_dir(&staging).unwrap().count(), 0);
}

/// E91: 同時実行 1 本上限（重複要求は `Busy` で即拒否）＋実行中キャンセル（`SIGKILL` 即終了・staging 掃除）。
#[test]
fn subprocess_concurrent_busy_and_cancel_sigkill_cleans_staging() {
    let dir = tempfile::tempdir().unwrap();
    let staging = dir.path().join("staging");
    let provider = Arc::new(provider_with_args(&[WORKER_ARG, "--fault=sleep"]));
    let rgba = Arc::new(half_bright_rgba(16, 16));
    let cancel_flag = Arc::new(AtomicBool::new(false));

    let p1 = Arc::clone(&provider);
    let r1 = Arc::clone(&rgba);
    let s1 = staging.clone();
    let f1 = Arc::clone(&cancel_flag);
    let handle = std::thread::spawn(move || {
        let req = MlMaskRequest {
            generator: MlGenerator::Foreground,
            color_space: MlColorSpace::Srgb,
            width: 16,
            height: 16,
            rgba_premultiplied: (*r1).clone(),
            staging_dir: s1,
        };
        p1.generate_mask(req, &FlagMonitor { canceled: f1 })
    });

    // 1 本目が起動して busy=true になるまで少し待つ
    let wait_start = Instant::now();
    while !provider.is_busy() && wait_start.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(provider.is_busy(), "1 本目が実行中になるはず");

    // 重複要求は即 Busy 拒否
    let req2 = MlMaskRequest {
        generator: MlGenerator::Person,
        color_space: MlColorSpace::Srgb,
        width: 16,
        height: 16,
        rgba_premultiplied: (*rgba).clone(),
        staging_dir: staging.clone(),
    };
    let err2 = provider.generate_mask(req2, &NoMonitor).unwrap_err();
    assert!(matches!(err2, MlWorkerError::Busy(_)), "{err2:?}");

    // 1 本目を中止 → 15 秒待たずに即 SIGKILL されて Canceled を返す
    let cancel_at = Instant::now();
    cancel_flag.store(true, Ordering::Release);
    let res1 = handle.join().unwrap();
    assert!(matches!(res1, Err(MlWorkerError::Canceled)), "{res1:?}");
    assert!(
        cancel_at.elapsed() < Duration::from_secs(3),
        "SIGKILL 中止が遅すぎます: {:?}",
        cancel_at.elapsed()
    );
    assert!(!provider.is_busy());
    assert_eq!(std::fs::read_dir(&staging).unwrap().count(), 0);
}

/// E91: タイムアウト・クラッシュ・破損応答・ビルド印不一致・`AllocMeter` 上限超過の異常系をすべて検証。
#[test]
fn subprocess_handles_timeout_crash_corrupt_foreign_and_alloc_limit() {
    let dir = tempfile::tempdir().unwrap();
    let staging = dir.path().join("staging");
    let rgba = half_bright_rgba(16, 16);
    let make_req = || MlMaskRequest {
        generator: MlGenerator::Foreground,
        color_space: MlColorSpace::Srgb,
        width: 16,
        height: 16,
        rgba_premultiplied: rgba.clone(),
        staging_dir: staging.clone(),
    };

    // 1. タイムアウト（300ms 上限で 15 秒 sleep 子を SIGKILL）
    let p_timeout = provider_with_args(&[WORKER_ARG, "--fault=sleep"])
        .with_deadline(Duration::from_millis(300));
    let started = Instant::now();
    let err = p_timeout.generate_mask(make_req(), &NoMonitor).unwrap_err();
    assert!(matches!(err, MlWorkerError::Timeout(_)), "{err:?}");
    assert!(started.elapsed() < Duration::from_secs(3));

    // 2. 子クラッシュ（abort）
    let p_crash = provider_with_args(&[WORKER_ARG, "--fault=crash"]);
    let err = p_crash.generate_mask(make_req(), &NoMonitor).unwrap_err();
    assert!(matches!(err, MlWorkerError::Failed(_)), "{err:?}");

    // 3. 破損応答
    let p_corrupt = provider_with_args(&[WORKER_ARG, "--fault=corrupt"]);
    let err = p_corrupt.generate_mask(make_req(), &NoMonitor).unwrap_err();
    assert!(matches!(err, MlWorkerError::Failed(_)), "{err:?}");

    // 4. ビルド印不一致（Unavailable）
    let p_foreign = provider_with_args(&[WORKER_ARG, "--fault=wrong-stamp"]);
    let err = p_foreign.generate_mask(make_req(), &NoMonitor).unwrap_err();
    assert!(matches!(err, MlWorkerError::Unavailable(_)), "{err:?}");

    // 5. AllocMeter 確保上限超過（MemoryLimit）
    let p_oom = provider_with_args(&[WORKER_ARG, "--fault=alloc-bomb"]);
    let err = p_oom.generate_mask(make_req(), &NoMonitor).unwrap_err();
    assert!(matches!(err, MlWorkerError::MemoryLimit(_)), "{err:?}");

    // 6. 実行ファイル不在（Unavailable）
    let p_missing = ProcessMlMaskProvider::new(WorkerCommand::new(
        "/nonexistent/kura-ml-worker",
        [WORKER_ARG],
    ));
    let err = p_missing.generate_mask(make_req(), &NoMonitor).unwrap_err();
    assert!(matches!(err, MlWorkerError::Unavailable(_)), "{err:?}");

    // 全異常終了経路で staging/ 残骸 0 件
    assert_eq!(std::fs::read_dir(&staging).unwrap().count(), 0);

    // 7. 親強制終了を模した staging/ml-* 残骸が次回起動時の `library::integrity::clean_staging` で回収されること
    let lib = Library::create(&dir.path().join("L2")).unwrap();
    let orphan_dir = lib.layout().staging_dir().join("ml-99999-1");
    std::fs::create_dir_all(&orphan_dir).unwrap();
    std::fs::write(orphan_dir.join("input.raw"), b"leftover").unwrap();
    let removed = clean_staging(lib.layout(), &[]).unwrap();
    assert_eq!(removed, 1);
    assert!(!orphan_dir.exists());
}
