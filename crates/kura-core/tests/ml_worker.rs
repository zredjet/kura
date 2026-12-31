//! 別プロセス ML ワーカー（`--kura-ml-worker`）の実サブプロセス結合テスト（M26 段 2・E91）。
//!
//! Linux CI・macOS 共通で `kura-ml-worker` バイナリを実起動し、正常推論（前景・人物リサイズ）・
//! 未検出・同時実行 1 本 `Busy` 拒否・実行中 `SIGKILL` 中止・タイムアウト・異常終了・破損応答・
//! ビルド識別子の不一致・`AllocMeter` 超過・`staging/ml-*` 掃除および `edit::ml_assets` 連携を検証する。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use kura_core::edit::ml_assets::{self, NewMlAsset};
use kura_core::library::{Library, check_files, clean_staging, ledger};
use kura_core::ml_models::{
    CompiledArtifactReceipt, InstallSource, InstalledReceipt, MlModelId, MlModelManager,
    ModelError, NoopModelCompiler, NoopModelDownloader, manifest as model_manifest, sha256_bytes,
    sha256_hex,
};
use kura_core::ml_worker::{
    MlColorSpace, MlGenerator, MlMaskOutcome, MlMaskProvider, MlMaskRequest, MlPatchOutcome,
    MlPatchRequest, MlSamDecodeRequest, MlSamEncodeRequest, MlWorkerError, ProcessMlMaskProvider,
    WORKER_ARG, WorkerCommand, sam2,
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

/// E91: タイムアウト・クラッシュ・破損応答・ビルド識別子の不一致・`AllocMeter` 上限超過の異常系をすべて検証。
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

    // 4. ビルド識別子の不一致（Unavailable）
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

/// E94（M26 段 5）：連続異常注入耐久テスト（SIGKILL 中止・タイムアウト・クラッシュ・破損応答・
/// ビルド識別子の不一致・`AllocMeter` 超過・未検出・重複 `Busy` 拒否を連続反復しても
/// ゾンビ／一時ファイル／台帳／busy 状態が一切汚れず、直後の正常推論が 1 バイト一致すること）
/// および親強制終了模擬からの起動時回復検証。
#[test]
fn e94_worker_fault_endurance_and_parent_crash_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let lib = Library::create(&dir.path().join("L_ENDURANCE")).unwrap();
    let staging = lib.layout().staging_dir();
    let rgba = half_bright_rgba(24, 24);
    let make_req = |generator: MlGenerator| MlMaskRequest {
        generator,
        color_space: MlColorSpace::Srgb,
        width: 24,
        height: 24,
        rgba_premultiplied: rgba.clone(),
        staging_dir: staging.clone(),
    };

    // 正常ベースラインを取得
    let good = provider_with_args(&[WORKER_ARG]);
    let MlMaskOutcome::Generated(baseline_fg) = good
        .generate_mask(make_req(MlGenerator::Foreground), &NoMonitor)
        .unwrap()
    else {
        panic!("expected baseline foreground mask");
    };
    let MlMaskOutcome::Generated(baseline_person) = good
        .generate_mask(make_req(MlGenerator::Person), &NoMonitor)
        .unwrap()
    else {
        panic!("expected baseline person mask");
    };

    // 3 ラウンド × 6 異常系（計 18 連続異常）を同一 staging 上で反復
    let p_sleep_cancel = Arc::new(provider_with_args(&[WORKER_ARG, "--fault=sleep"]));
    let p_timeout = provider_with_args(&[WORKER_ARG, "--fault=sleep"])
        .with_deadline(Duration::from_millis(300));
    let p_crash = provider_with_args(&[WORKER_ARG, "--fault=crash"]);
    let p_corrupt = provider_with_args(&[WORKER_ARG, "--fault=corrupt"]);
    let p_foreign = provider_with_args(&[WORKER_ARG, "--fault=wrong-stamp"]);
    let p_oom = provider_with_args(&[WORKER_ARG, "--fault=alloc-bomb"]);
    let p_empty = provider_with_args(&[WORKER_ARG, "--fault=empty"]);

    for round in 0..3 {
        // 1. 実行中 SIGKILL 中止 + 同時 Busy 拒否
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let p_bg = Arc::clone(&p_sleep_cancel);
        let req_bg = make_req(MlGenerator::Foreground);
        let f_bg = Arc::clone(&cancel_flag);
        let handle =
            std::thread::spawn(move || p_bg.generate_mask(req_bg, &FlagMonitor { canceled: f_bg }));
        let wait_t = Instant::now();
        while !p_sleep_cancel.is_busy() && wait_t.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(p_sleep_cancel.is_busy(), "round {round}: busy expected");
        assert!(matches!(
            p_sleep_cancel.generate_mask(make_req(MlGenerator::Person), &NoMonitor),
            Err(MlWorkerError::Busy(_))
        ));
        cancel_flag.store(true, Ordering::Release);
        assert!(matches!(
            handle.join().unwrap(),
            Err(MlWorkerError::Canceled)
        ));
        assert!(!p_sleep_cancel.is_busy());

        // 2. タイムアウト・クラッシュ・破損・異スタンプ・AllocMeter・未検出
        assert!(matches!(
            p_timeout.generate_mask(make_req(MlGenerator::Foreground), &NoMonitor),
            Err(MlWorkerError::Timeout(_))
        ));
        assert!(matches!(
            p_crash.generate_mask(make_req(MlGenerator::Foreground), &NoMonitor),
            Err(MlWorkerError::Failed(_))
        ));
        assert!(matches!(
            p_corrupt.generate_mask(make_req(MlGenerator::Person), &NoMonitor),
            Err(MlWorkerError::Failed(_))
        ));
        assert!(matches!(
            p_foreign.generate_mask(make_req(MlGenerator::Foreground), &NoMonitor),
            Err(MlWorkerError::Unavailable(_))
        ));
        assert!(matches!(
            p_oom.generate_mask(make_req(MlGenerator::Foreground), &NoMonitor),
            Err(MlWorkerError::MemoryLimit(_))
        ));
        assert_eq!(
            p_empty
                .generate_mask(make_req(MlGenerator::Person), &NoMonitor)
                .unwrap(),
            MlMaskOutcome::Empty
        );

        // 各ラウンド直後に staging/ 残骸が 0 件であること
        assert_eq!(
            std::fs::read_dir(&staging).unwrap().count(),
            0,
            "round {round} 後に staging 残骸あり"
        );
    }

    // 18 連続異常の直後でも正常推論が 1 バイト完全一致すること
    let MlMaskOutcome::Generated(after_fg) = good
        .generate_mask(make_req(MlGenerator::Foreground), &NoMonitor)
        .unwrap()
    else {
        panic!("expected foreground mask after fault endurance");
    };
    let MlMaskOutcome::Generated(after_person) = good
        .generate_mask(make_req(MlGenerator::Person), &NoMonitor)
        .unwrap()
    else {
        panic!("expected person mask after fault endurance");
    };
    assert_eq!(after_fg.png_bytes, baseline_fg.png_bytes);
    assert_eq!(after_person.png_bytes, baseline_person.png_bytes);

    // 親プロセス強制終了模擬：複数 staging/ml-* 残骸＋未参照 edit_ml_assets 行を残す
    for i in 1..=3 {
        let orphan = staging.join(format!("ml-88888-{i}"));
        std::fs::create_dir_all(&orphan).unwrap();
        std::fs::write(orphan.join("input.raw"), vec![0xAAu8; 64]).unwrap();
        std::fs::write(orphan.join("output.png"), b"partial").unwrap();
    }
    let pin1 = ml_assets::register_png(
        &lib,
        &baseline_fg.png_bytes,
        &NewMlAsset {
            generator: MlGenerator::Foreground.as_str(),
            params_json: "{}",
            input_digest: [0x11; 32],
            input_key: [0x21; 32],
            os_version: &baseline_fg.os_version,
            compute_device: &baseline_fg.compute_device,
        },
    )
    .unwrap();
    let pin2 = ml_assets::register_png(
        &lib,
        &baseline_person.png_bytes,
        &NewMlAsset {
            generator: MlGenerator::Person.as_str(),
            params_json: "{}",
            input_digest: [0x12; 32],
            input_key: [0x22; 32],
            os_version: &baseline_person.os_version,
            compute_device: &baseline_person.compute_device,
        },
    )
    .unwrap();
    // 親クラッシュでピン消滅・参照未登録のまま残った状態を再現
    drop(pin1);
    drop(pin2);
    assert_eq!(
        lib.db().read(ml_assets::unreferenced_asset_count).unwrap(),
        2
    );

    // 再起動クリーンアップ：clean_staging + sweep_unreferenced で 0 残骸・完全整合へ回復
    let removed_dirs = clean_staging(lib.layout(), &[]).unwrap();
    assert_eq!(removed_dirs, 3);
    assert_eq!(std::fs::read_dir(&staging).unwrap().count(), 0);
    let sweep = ml_assets::sweep_unreferenced(&lib).unwrap();
    assert_eq!(sweep.removed_rows, 2);
    assert_eq!(
        lib.db().read(ml_assets::unreferenced_asset_count).unwrap(),
        0
    );
    assert_eq!(lib.db().read(ledger::unreferenced).unwrap(), 0);
    assert_eq!(check_files(lib.db(), lib.layout()).unwrap(), (0, 0));
}

/// E94（M26 段 5）：`ml_wire` 構造化ファズの常時 CI スモーク（全シード＋決定的擬似乱数変異 2,000 回）。
#[test]
fn e94_ml_wire_fuzz_smoke() {
    use kura_core::ml_worker::fuzz::{fuzz_ml_wire, ml_wire_seeds};

    let seeds = ml_wire_seeds();
    assert!(!seeds.is_empty());
    for seed in &seeds {
        fuzz_ml_wire(seed);
    }

    // ハーメティック性検証：実在ファイル／書き込み可能パスを含む正当 RequestHead を経路 3 へ流しても
    // ホスト FS へ一切読み書きしないこと（output.png が作られないこと）
    {
        let dir = tempfile::tempdir().unwrap();
        let real_in = dir.path().join("host_in.raw");
        let real_out = dir.path().join("host_out.png");
        std::fs::write(&real_in, [255u8; 4 * 4 * 4]).unwrap();
        let req = kura_core::ml_worker::wire::RequestHead {
            protocol: kura_core::ml_worker::wire::PROTOCOL_VERSION,
            stamp: r#"{"protocol":2,"core":"0.3.0","engine":"0.3.0","profile":"fuzz"}"#.into(),
            generator: "vision.foreground/1".into(),
            params: serde_json::json!({}),
            width: 4,
            height: 4,
            color_space: MlColorSpace::Srgb,
            input_path: real_in.to_string_lossy().into_owned(),
            output_path: real_out.to_string_lossy().into_owned(),
            deadline_ms: 30_000,
            output_kind: kura_core::ml_worker::wire::MlOutputKind::MaskGray8,
            model_dir: None,
            mask_path: None,
            embedding_dir: None,
        };
        let mut framed = vec![3u8];
        kura_core::ml_worker::wire::write_request(&mut framed, &req).unwrap();
        fuzz_ml_wire(&framed);
        assert!(
            !real_out.exists(),
            "fuzz 経路 3 がホスト FS へ出力を書いています"
        );
    }

    // 決定的 xorshift64* でシード変異および生バイト列を 2,000 回流して無パニック・不変条件を常時検査
    let mut state: u64 = 0x51A7_E940_2026_1226;
    let mut next_u64 = || {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        state.wrapping_mul(0x2545_F491_4F6C_DD1D)
    };
    for i in 0..2_000usize {
        let mut buf = seeds[i % seeds.len()].clone();
        let mut_ops = (next_u64() % 5) as usize + 1;
        for _ in 0..mut_ops {
            let op = next_u64() % 4;
            match op {
                0 if !buf.is_empty() => {
                    let idx = (next_u64() as usize) % buf.len();
                    buf[idx] ^= (next_u64() & 0xFF) as u8;
                }
                1 => {
                    let byte = (next_u64() & 0xFF) as u8;
                    buf.push(byte);
                }
                2 if buf.len() > 1 => {
                    let new_len = ((next_u64() as usize) % buf.len()).max(1);
                    buf.truncate(new_len);
                }
                _ => {
                    let len = ((next_u64() as usize) % 96) + 1;
                    buf.clear();
                    for _ in 0..len {
                        buf.push((next_u64() & 0xFF) as u8);
                    }
                }
            }
        }
        fuzz_ml_wire(&buf);
    }
}

/// テスト用に最小限の `LaMa512.mlmodelc` + `installed.json` を配置し、`MlModelStatus::Ready` を作る。
#[allow(clippy::unwrap_used)]
fn install_fake_lama_bundle(models_dir: &std::path::Path) -> Arc<MlModelManager> {
    let m = model_manifest(MlModelId::Lama);
    let digest = m.manifest_digest();
    let short = &digest[..16];
    let target = models_dir.join(MlModelId::Lama.slug()).join(short);
    let bundle_dir = target.join("LaMa512.mlmodelc");
    std::fs::create_dir_all(bundle_dir.join("weights")).unwrap();
    let files: [(&str, &[u8]); 3] = [
        ("coremldata.bin", b"coreml-meta"),
        ("model.mil", b"program(1.3) {}"),
        ("weights/weight.bin", b"lama-weights"),
    ];
    let mut tree_hasher = kura_core::ml_models::Sha256::new();
    for (rel, body) in files {
        std::fs::write(bundle_dir.join(rel), body).unwrap();
        let fsha = sha256_hex(body);
        tree_hasher.update(rel.as_bytes());
        tree_hasher.update(b"\t");
        tree_hasher.update(fsha.as_bytes());
        tree_hasher.update(b"\t");
        tree_hasher.update(body.len().to_string().as_bytes());
        tree_hasher.update(b"\n");
    }
    let receipt = InstalledReceipt {
        model_id: MlModelId::Lama.id().to_string(),
        manifest_digest: digest,
        installed_at: 1_700_000_000_000,
        size_bytes: files.iter().map(|(_, b)| b.len() as u64).sum(),
        source: InstallSource::LocalImport,
        compiled_artifacts: vec![CompiledArtifactReceipt {
            name: "LaMa512.mlmodelc".to_string(),
            sha256: tree_hasher.finalize_hex(),
        }],
    };
    std::fs::write(
        target.join("installed.json"),
        serde_json::to_vec(&receipt).unwrap(),
    )
    .unwrap();
    let _ = sha256_bytes;
    Arc::new(MlModelManager::new(
        models_dir.to_path_buf(),
        Arc::new(NoopModelDownloader),
        Arc::new(NoopModelCompiler),
    ))
}

fn patch_test_inputs(w: u32, h: u32) -> (Vec<u8>, Vec<u8>) {
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    let mut mask = vec![0u8; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let off = ((y * w + x) * 4) as usize;
            let in_hole = (12..20).contains(&x) && (8..16).contains(&y);
            if in_hole {
                rgba[off] = 240;
                rgba[off + 1] = 10;
                rgba[off + 2] = 10;
                rgba[off + 3] = 255;
                mask[(y * w + x) as usize] = 255;
            } else {
                rgba[off] = 60;
                rgba[off + 1] = 140;
                rgba[off + 2] = 210;
                rgba[off + 3] = 255;
            }
        }
    }
    (rgba, mask)
}

#[test]
fn subprocess_patch_lama_wire_v2_deterministic_and_lease_blocks_delete() {
    let dir = tempfile::tempdir().unwrap();
    let staging = dir.path().join("staging");
    let models_dir = dir.path().join("models");
    let mgr = install_fake_lama_bundle(&models_dir);
    let provider = provider_with_args(&[WORKER_ARG]).with_ml_models(Arc::clone(&mgr));
    assert!(provider.supports(MlGenerator::Lama));
    assert!(provider.supports(MlGenerator::Sam2));
    assert!(provider.supports(MlGenerator::BiRefNet));

    let (w, h) = (32u32, 24u32);
    let (rgba, mask) = patch_test_inputs(w, h);
    let make_req = || MlPatchRequest {
        generator: MlGenerator::Lama,
        color_space: MlColorSpace::Srgb,
        width: w,
        height: h,
        rgba_straight: rgba.clone(),
        mask_gray8: mask.clone(),
        staging_dir: staging.clone(),
    };
    let MlPatchOutcome::Generated(a) = provider.generate_patch(make_req(), &NoMonitor).unwrap()
    else {
        panic!("expected generated patch");
    };
    let MlPatchOutcome::Generated(b) = provider.generate_patch(make_req(), &NoMonitor).unwrap()
    else {
        panic!("expected generated patch on 2nd run");
    };
    assert_eq!(a.png_bytes, b.png_bytes);
    assert_eq!(a.bbox, [0, 0, w, h]);
    assert_eq!((a.width, a.height), (w, h));
    assert!(a.non_zero_pixels > 0);
    assert_eq!(std::fs::read_dir(&staging).unwrap().count(), 0);

    // エンジン固定デコーダで Rgba8 復号でき、マスク外画素は [0, 0, 0, 0] でリークゼロ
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
        panic!("expected image");
    };
    assert_eq!(img.px.format(), PixelFormat::Rgba8);
    let rows = img.px.to_rows().unwrap();
    for i in 0..mask.len() {
        let p = &rows[i * 4..i * 4 + 4];
        if mask[i] == 0 {
            assert_eq!(p, &[0, 0, 0, 0]);
        } else {
            assert_eq!(p[3], 255);
            assert!(
                p[2] > p[0],
                "masked pixel should use neighbor blue average: {p:?}"
            );
        }
    }

    // 推論実行中は ModelInferenceLease により delete() が Busy 拒否されること
    let sleeper = Arc::new(
        provider_with_args(&[WORKER_ARG, "--fault=sleep"]).with_ml_models(Arc::clone(&mgr)),
    );
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let s1 = Arc::clone(&sleeper);
    let f1 = Arc::clone(&cancel_flag);
    let req_sleep = make_req();
    let handle =
        std::thread::spawn(move || s1.generate_patch(req_sleep, &FlagMonitor { canceled: f1 }));
    let wait_start = Instant::now();
    while !sleeper.is_busy() && wait_start.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(sleeper.is_busy());
    let del_err = mgr.delete(MlModelId::Lama).unwrap_err();
    assert!(matches!(del_err, ModelError::Busy(_)), "{del_err:?}");

    cancel_flag.store(true, Ordering::Release);
    let res = handle.join().unwrap();
    assert!(matches!(res, Err(MlWorkerError::Canceled)), "{res:?}");
    assert_eq!(std::fs::read_dir(&staging).unwrap().count(), 0);
}

#[test]
fn subprocess_patch_rejects_bad_bbox_and_maps_model_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let staging = dir.path().join("staging");
    let (w, h) = (32u32, 24u32);
    let (rgba, mask) = patch_test_inputs(w, h);
    let make_req = || MlPatchRequest {
        generator: MlGenerator::Lama,
        color_space: MlColorSpace::Srgb,
        width: w,
        height: h,
        rgba_straight: rgba.clone(),
        mask_gray8: mask.clone(),
        staging_dir: staging.clone(),
    };

    // 1. 未導入モデルは ModelUnavailable { corrupt: false }
    let missing_mgr = Arc::new(MlModelManager::new(
        dir.path().join("missing-models"),
        Arc::new(NoopModelDownloader),
        Arc::new(NoopModelCompiler),
    ));
    let p_missing = provider_with_args(&[WORKER_ARG]).with_ml_models(missing_mgr);
    let err = p_missing
        .generate_patch(make_req(), &NoMonitor)
        .unwrap_err();
    assert!(
        matches!(err, MlWorkerError::ModelUnavailable { corrupt: false, .. }),
        "{err:?}"
    );

    // 2. 破損モデルは ModelUnavailable { corrupt: true }
    let corrupt_dir = dir.path().join("corrupt-models");
    let corrupt_mgr = install_fake_lama_bundle(&corrupt_dir);
    let target_dir = corrupt_dir
        .join(MlModelId::Lama.slug())
        .join(&model_manifest(MlModelId::Lama).manifest_digest()[..16]);
    std::fs::remove_file(target_dir.join("LaMa512.mlmodelc/weights/weight.bin")).unwrap();
    let p_corrupt = provider_with_args(&[WORKER_ARG]).with_ml_models(corrupt_mgr);
    let err = p_corrupt
        .generate_patch(make_req(), &NoMonitor)
        .unwrap_err();
    assert!(
        matches!(err, MlWorkerError::ModelUnavailable { corrupt: true, .. }),
        "{err:?}"
    );

    // 3. 子の範囲外 bbox 応答は親検証で拒否
    let ok_mgr = install_fake_lama_bundle(&dir.path().join("ok-models"));
    let p_bad_bbox =
        provider_with_args(&[WORKER_ARG, "--fault=bad-bbox"]).with_ml_models(Arc::clone(&ok_mgr));
    let err = p_bad_bbox
        .generate_patch(make_req(), &NoMonitor)
        .unwrap_err();
    assert!(matches!(err, MlWorkerError::Failed(_)), "{err:?}");
    assert_eq!(std::fs::read_dir(&staging).unwrap().count(), 0);

    // 4. 正しい bbox ヘッダに別寸法 (1×1) PNG を返す異常応答は実 PNG 寸法検証で拒否
    let p_bad_dims =
        provider_with_args(&[WORKER_ARG, "--fault=bad-png-dims"]).with_ml_models(ok_mgr);
    let err = p_bad_dims
        .generate_patch(make_req(), &NoMonitor)
        .unwrap_err();
    assert!(
        matches!(err, MlWorkerError::Failed(ref m) if m.contains("実形状")),
        "{err:?}"
    );
    assert_eq!(std::fs::read_dir(&staging).unwrap().count(), 0);
}

#[test]
fn child_model_unavailable_emits_structured_corrupt_flag_and_lease_cancels() {
    use kura_core::ml_worker::wire::{
        MlOutputKind, REPLY_MAGIC, ReplyHead, ReplyStatus, RequestHead, WireErrorCode,
    };
    use kura_core::ml_worker::{MlBackend, MlBackendError, MlBackendMeta, RawMask, RawPatch};

    struct UnavailableBackend {
        corrupt: bool,
    }

    impl MlBackend for UnavailableBackend {
        fn env_meta(&self) -> MlBackendMeta {
            MlBackendMeta {
                os_version: "test-os".into(),
                compute_device: "test-dev".into(),
            }
        }
        fn run(
            &self,
            _generator: MlGenerator,
            _color_space: MlColorSpace,
            _rgba: &[u8],
            _width: u32,
            _height: u32,
            _model_dir: Option<&std::path::Path>,
        ) -> Result<Option<RawMask>, MlBackendError> {
            Ok(None)
        }
        fn run_patch(
            &self,
            _generator: MlGenerator,
            _color_space: MlColorSpace,
            _rgba_straight: &[u8],
            _mask_gray8: &[u8],
            _width: u32,
            _height: u32,
            _model_dir: &std::path::Path,
        ) -> Result<Option<RawPatch>, MlBackendError> {
            Err(MlBackendError::ModelUnavailable {
                corrupt: self.corrupt,
                message: "モデル読込失敗（構造化テスト）".into(),
            })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let in_path = dir.path().join("in.raw");
    let mask_path = dir.path().join("mask.raw");
    let out_path = dir.path().join("out.png");
    let model_dir = dir.path().join("model");
    std::fs::create_dir_all(model_dir.join("LaMa512.mlmodelc")).unwrap();
    std::fs::write(&in_path, vec![128u8; 4 * 4 * 4]).unwrap();
    std::fs::write(&mask_path, vec![255u8; 4 * 4]).unwrap();

    let stamp = kura_core::ml_worker::build_stamp();
    for corrupt in [false, true] {
        let req = RequestHead {
            protocol: kura_core::ml_worker::wire::PROTOCOL_VERSION,
            stamp: stamp.clone(),
            generator: MlGenerator::Lama.as_str().into(),
            params: serde_json::json!({}),
            width: 4,
            height: 4,
            color_space: MlColorSpace::Srgb,
            input_path: in_path.to_string_lossy().into_owned(),
            output_path: out_path.to_string_lossy().into_owned(),
            deadline_ms: 30_000,
            output_kind: MlOutputKind::PatchRgba8,
            model_dir: Some(model_dir.to_string_lossy().into_owned()),
            mask_path: Some(mask_path.to_string_lossy().into_owned()),
            embedding_dir: None,
        };
        let mut reply_buf = Vec::new();
        let meter = kura_core::ml_worker::AllocMeter::new();
        kura_core::ml_worker::child::serve_request(
            &UnavailableBackend { corrupt },
            &stamp,
            Ok(req),
            Some(&meter),
            true,
            &mut reply_buf,
        )
        .unwrap();
        assert_eq!(&reply_buf[..8], &REPLY_MAGIC);
        let len = u32::from_le_bytes(reply_buf[8..12].try_into().unwrap()) as usize;
        let reply: ReplyHead = serde_json::from_slice(&reply_buf[12..12 + len]).unwrap();
        assert_eq!(reply.status, ReplyStatus::Error);
        assert_eq!(reply.error_code, Some(WireErrorCode::ModelUnavailable));
        assert_eq!(reply.model_corrupt, Some(corrupt));
        assert!(!out_path.exists());
    }

    // 初回 SHA-256 検証中のキャンセル応答
    let mgr = install_fake_lama_bundle(&dir.path().join("cancel-models"));
    let pre_canceled = FlagMonitor {
        canceled: Arc::new(AtomicBool::new(true)),
    };
    let err = match mgr.acquire_inference_lease_cancellable(MlModelId::Lama, Some(&pre_canceled)) {
        Ok(_) => panic!("expected ModelError::Canceled"),
        Err(e) => e,
    };
    assert!(matches!(err, ModelError::Canceled), "{err:?}");
}

/// テスト用に最小限の SAM 2.1 tiny 3 バンドル + `installed.json` を配置し、`MlModelStatus::Ready` を作る。
#[allow(clippy::unwrap_used)]
fn install_fake_sam2_bundles(models_dir: &std::path::Path) -> Arc<MlModelManager> {
    let m = model_manifest(MlModelId::Sam2);
    let digest = m.manifest_digest();
    let short = &digest[..16];
    let target = models_dir.join(MlModelId::Sam2.slug()).join(short);
    let mut artifacts = Vec::new();
    let mut total_size = 0u64;
    for bundle in [
        sam2::SAM2_IMAGE_ENCODER_BUNDLE,
        sam2::SAM2_PROMPT_ENCODER_BUNDLE,
        sam2::SAM2_MASK_DECODER_BUNDLE,
    ] {
        let bdir = target.join(bundle);
        std::fs::create_dir_all(bdir.join("weights")).unwrap();
        let files: [(&str, &[u8]); 3] = [
            ("coremldata.bin", b"coreml-meta"),
            ("model.mil", b"program(1.3) {}"),
            ("weights/weight.bin", bundle.as_bytes()),
        ];
        let mut tree_hasher = kura_core::ml_models::Sha256::new();
        for (rel, body) in files {
            std::fs::write(bdir.join(rel), body).unwrap();
            total_size += body.len() as u64;
            let fsha = sha256_hex(body);
            tree_hasher.update(rel.as_bytes());
            tree_hasher.update(b"\t");
            tree_hasher.update(fsha.as_bytes());
            tree_hasher.update(b"\t");
            tree_hasher.update(body.len().to_string().as_bytes());
            tree_hasher.update(b"\n");
        }
        artifacts.push(CompiledArtifactReceipt {
            name: bundle.to_string(),
            sha256: tree_hasher.finalize_hex(),
        });
    }
    let receipt = InstalledReceipt {
        model_id: MlModelId::Sam2.id().to_string(),
        manifest_digest: digest,
        installed_at: 1_700_000_000_000,
        size_bytes: total_size,
        source: InstallSource::LocalImport,
        compiled_artifacts: artifacts,
    };
    std::fs::write(
        target.join("installed.json"),
        serde_json::to_vec(&receipt).unwrap(),
    )
    .unwrap();
    Arc::new(MlModelManager::new(
        models_dir.to_path_buf(),
        Arc::new(NoopModelDownloader),
        Arc::new(NoopModelCompiler),
    ))
}

/// M32b-3: 実サブプロセス SAM 2.1 2 段階 E2E（Stage 1 エンコード → 8 MiB 埋め込みキャッシュ公開 →
/// Stage 2 再エンコードなし positive/negative デコード・`ModelInferenceLease` 排他・未導入/破損時 `ModelUnavailable`）。
#[test]
fn subprocess_sam2_two_stage_encode_decode_cache_lease_and_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let staging = dir.path().join("staging");
    let models_dir = dir.path().join("models");
    let mgr = install_fake_sam2_bundles(&models_dir);
    let provider = provider_with_args(&[WORKER_ARG]).with_ml_models(Arc::clone(&mgr));
    assert!(provider.supports(MlGenerator::Sam2));

    let (w, h) = (64u32, 48u32);
    let rgba = half_bright_rgba(w, h);
    let model_sha = model_manifest(MlModelId::Sam2).manifest_digest();
    let cache_key = sam2::embedding_cache_key(&[0x55u8; 32], &model_sha, w, h);

    // 1. Stage 1 エンコード → staging/sam2-emb/<key>/ へ 8.00 MiB を原子的に公開
    let enc = provider
        .sam_encode(
            MlSamEncodeRequest {
                color_space: MlColorSpace::Srgb,
                width: w,
                height: h,
                rgba_straight: rgba,
                cache_key: cache_key.clone(),
                staging_dir: staging.clone(),
            },
            &NoMonitor,
        )
        .unwrap();
    assert!(sam2::validate_cached_embedding(
        &enc.embedding_dir,
        &cache_key
    ));
    assert_eq!(enc.compute_device, "synthetic-sam2");

    // 2. Stage 2 デコード（1 点 positive、再エンコードなし・input.raw 作成なし）
    let MlMaskOutcome::Generated(m1) = provider
        .sam_decode(
            MlSamDecodeRequest {
                width: w,
                height: h,
                points: vec![sam2::SamPoint {
                    x: 16.0,
                    y: 24.0,
                    positive: true,
                }],
                embedding_dir: enc.embedding_dir.clone(),
                staging_dir: staging.clone(),
            },
            &NoMonitor,
        )
        .unwrap()
    else {
        panic!("expected generated SAM2 mask");
    };
    assert_eq!((m1.width, m1.height), (w, h));
    assert!(m1.non_zero_pixels > 0);
    // 同じ点での再実行は 1 バイト一致
    let MlMaskOutcome::Generated(m1_again) = provider
        .sam_decode(
            MlSamDecodeRequest {
                width: w,
                height: h,
                points: vec![sam2::SamPoint {
                    x: 16.0,
                    y: 24.0,
                    positive: true,
                }],
                embedding_dir: enc.embedding_dir.clone(),
                staging_dir: staging.clone(),
            },
            &NoMonitor,
        )
        .unwrap()
    else {
        panic!("expected deterministic repeat SAM2 mask");
    };
    assert_eq!(m1.png_bytes, m1_again.png_bytes);

    // 3. Stage 2 デコード（positive + negative クリックで除外が効いて非ゼロ画素数が減ること）
    let MlMaskOutcome::Generated(m2) = provider
        .sam_decode(
            MlSamDecodeRequest {
                width: w,
                height: h,
                points: vec![
                    sam2::SamPoint {
                        x: 16.0,
                        y: 24.0,
                        positive: true,
                    },
                    sam2::SamPoint {
                        x: 20.0,
                        y: 24.0,
                        positive: false,
                    },
                ],
                embedding_dir: enc.embedding_dir.clone(),
                staging_dir: staging.clone(),
            },
            &NoMonitor,
        )
        .unwrap()
    else {
        panic!("expected pos+neg SAM2 mask");
    };
    assert!(
        m2.non_zero_pixels < m1.non_zero_pixels,
        "negative click should shrink mask: {} vs {}",
        m2.non_zero_pixels,
        m1.non_zero_pixels
    );

    // 4. 推論実行中は ModelInferenceLease により delete(Sam2) が Busy 拒否されること
    let sleeper = Arc::new(
        provider_with_args(&[WORKER_ARG, "--fault=sleep"]).with_ml_models(Arc::clone(&mgr)),
    );
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let s1 = Arc::clone(&sleeper);
    let f1 = Arc::clone(&cancel_flag);
    let emb_for_thread = enc.embedding_dir.clone();
    let stg_for_thread = staging.clone();
    let handle = std::thread::spawn(move || {
        s1.sam_decode(
            MlSamDecodeRequest {
                width: w,
                height: h,
                points: vec![sam2::SamPoint {
                    x: 16.0,
                    y: 24.0,
                    positive: true,
                }],
                embedding_dir: emb_for_thread,
                staging_dir: stg_for_thread,
            },
            &FlagMonitor { canceled: f1 },
        )
    });
    let wait_start = Instant::now();
    while !sleeper.is_busy() && wait_start.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(sleeper.is_busy());
    let del_err = mgr.delete(MlModelId::Sam2).unwrap_err();
    assert!(matches!(del_err, ModelError::Busy(_)), "{del_err:?}");
    cancel_flag.store(true, Ordering::Release);
    assert!(matches!(
        handle.join().unwrap(),
        Err(MlWorkerError::Canceled)
    ));

    // 5. 未導入モデルは ModelUnavailable { corrupt: false }
    let missing_mgr = Arc::new(MlModelManager::new(
        dir.path().join("missing-sam2"),
        Arc::new(NoopModelDownloader),
        Arc::new(NoopModelCompiler),
    ));
    let p_missing = provider_with_args(&[WORKER_ARG]).with_ml_models(missing_mgr);
    let err = p_missing
        .sam_decode(
            MlSamDecodeRequest {
                width: w,
                height: h,
                points: vec![sam2::SamPoint {
                    x: 16.0,
                    y: 24.0,
                    positive: true,
                }],
                embedding_dir: enc.embedding_dir.clone(),
                staging_dir: staging.clone(),
            },
            &NoMonitor,
        )
        .unwrap_err();
    assert!(
        matches!(err, MlWorkerError::ModelUnavailable { corrupt: false, .. }),
        "{err:?}"
    );

    // 6. 破損モデルは ModelUnavailable { corrupt: true }
    let corrupt_dir = dir.path().join("corrupt-sam2");
    let corrupt_mgr = install_fake_sam2_bundles(&corrupt_dir);
    let target_dir = corrupt_dir
        .join(MlModelId::Sam2.slug())
        .join(&model_sha[..16]);
    std::fs::remove_file(
        target_dir
            .join(sam2::SAM2_MASK_DECODER_BUNDLE)
            .join("weights/weight.bin"),
    )
    .unwrap();
    let p_corrupt = provider_with_args(&[WORKER_ARG]).with_ml_models(corrupt_mgr);
    let err = p_corrupt
        .sam_decode(
            MlSamDecodeRequest {
                width: w,
                height: h,
                points: vec![sam2::SamPoint {
                    x: 16.0,
                    y: 24.0,
                    positive: true,
                }],
                embedding_dir: enc.embedding_dir.clone(),
                staging_dir: staging.clone(),
            },
            &NoMonitor,
        )
        .unwrap_err();
    assert!(
        matches!(err, MlWorkerError::ModelUnavailable { corrupt: true, .. }),
        "{err:?}"
    );
}

/// テスト用に最小限の BiRefNet-lite バンドル + `installed.json` を配置し、`MlModelStatus::Ready` を作る。
/// `PrecompiledMlModelC` のサイズ検証を満たすためスパースファイル（実ディスク消費ほぼ 0）で作成する。
#[allow(clippy::unwrap_used)]
fn install_fake_birefnet_bundle(models_dir: &std::path::Path) -> Arc<MlModelManager> {
    let m = model_manifest(MlModelId::BiRefNet);
    let digest = m.manifest_digest();
    let short = &digest[..16];
    let target = models_dir.join(MlModelId::BiRefNet.slug()).join(short);
    let bundle = kura_core::ml_worker::birefnet::BIREFNET_BUNDLE_NAME;
    let bdir = target.join(bundle);
    let prefix = format!("{bundle}/");

    let mut rel_entries: Vec<(String, u64)> = Vec::new();
    let mut total_size = 0u64;
    for f in m.files {
        let fp = target.join(f.rel_path);
        if let Some(parent) = fp.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let file = std::fs::File::create(&fp).unwrap();
        file.set_len(f.size_bytes).unwrap();
        total_size += f.size_bytes;
        let rel = f.rel_path.strip_prefix(&prefix).unwrap().to_string();
        rel_entries.push((rel, f.size_bytes));
    }
    rel_entries.sort_by(|a, b| a.0.cmp(&b.0));

    let zeros = vec![0u8; 64 * 1024];
    let mut tree_hasher = kura_core::ml_models::Sha256::new();
    for (rel, sz) in rel_entries {
        let mut fhasher = kura_core::ml_models::Sha256::new();
        let mut rem = sz;
        while rem > 0 {
            let chunk = (rem as usize).min(zeros.len());
            fhasher.update(&zeros[..chunk]);
            rem -= chunk as u64;
        }
        let fsha = fhasher.finalize_hex();
        tree_hasher.update(rel.as_bytes());
        tree_hasher.update(b"\t");
        tree_hasher.update(fsha.as_bytes());
        tree_hasher.update(b"\t");
        tree_hasher.update(sz.to_string().as_bytes());
        tree_hasher.update(b"\n");
    }
    assert!(bdir.is_dir());
    let receipt = InstalledReceipt {
        model_id: MlModelId::BiRefNet.id().to_string(),
        manifest_digest: digest,
        installed_at: 1_700_000_000_000,
        size_bytes: total_size,
        source: InstallSource::LocalImport,
        compiled_artifacts: vec![CompiledArtifactReceipt {
            name: bundle.to_string(),
            sha256: tree_hasher.finalize_hex(),
        }],
    };
    std::fs::write(
        target.join("installed.json"),
        serde_json::to_vec(&receipt).unwrap(),
    )
    .unwrap();
    Arc::new(MlModelManager::new(
        models_dir.to_path_buf(),
        Arc::new(NoopModelDownloader),
        Arc::new(NoopModelCompiler),
    ))
}

/// M32b-4: 実サブプロセス BiRefNet E2E（合成マスク生成・Vision との出力差異・
/// `ModelDir` 欠落/破損時 `ModelUnavailable`・`MlModelManager` 未導入/破損時 `ModelUnavailable`・
/// `acquire_inference_lease` が `BiRefNet` でも `delete()` を排他すること）。
#[test]
fn subprocess_birefnet_mask_lease_and_unavailable() {
    use kura_core::ml_worker::wire::{
        MlOutputKind, PROTOCOL_VERSION, ReplyReader, ReplyStatus, RequestHead, WireErrorCode,
        write_request,
    };
    use std::io::Write;
    use std::process::{Command, Stdio};

    let dir = tempfile::tempdir().unwrap();
    let staging = dir.path().join("staging");
    std::fs::create_dir_all(&staging).unwrap();
    let models_dir = dir.path().join("models");
    let fake_model_dir = dir.path().join("fake-birefnet");
    let fake_bundle = fake_model_dir.join(kura_core::ml_worker::birefnet::BIREFNET_BUNDLE_NAME);
    std::fs::create_dir_all(&fake_bundle).unwrap();

    let (w, h) = (48u32, 36u32);
    let rgba = half_bright_rgba(w, h);
    let in_path = staging.join("bi_in.raw");
    let out_bi = staging.join("bi_out.png");
    let out_bad = staging.join("bi_bad.png");
    std::fs::write(&in_path, &rgba).unwrap();

    let stamp = kura_core::ml_worker::build_stamp();
    let run_worker_raw = |head: &RequestHead| {
        let mut req_bytes = Vec::new();
        write_request(&mut req_bytes, head).unwrap();
        let mut child = Command::new(worker_bin())
            .arg(WORKER_ARG)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(&req_bytes).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "worker failed: {:?}", output);
        let mut reader = ReplyReader::new(&stamp);
        reader.push(&output.stdout).unwrap();
        reader.finish().unwrap()
    };

    // 1. 実サブプロセス kura-ml-worker で BiRefNet 合成マスク生成（compute_device == "synthetic-birefnet"）
    let bi_head = RequestHead {
        protocol: PROTOCOL_VERSION,
        stamp: stamp.clone(),
        generator: MlGenerator::BiRefNet.as_str().to_string(),
        params: serde_json::json!({}),
        width: w,
        height: h,
        color_space: MlColorSpace::Srgb,
        input_path: in_path.to_str().unwrap().to_string(),
        output_path: out_bi.to_str().unwrap().to_string(),
        deadline_ms: 15_000,
        output_kind: MlOutputKind::MaskGray8,
        model_dir: Some(fake_model_dir.to_str().unwrap().to_string()),
        mask_path: None,
        embedding_dir: None,
    };
    let reply = run_worker_raw(&bi_head);
    assert_eq!(reply.status, ReplyStatus::Ok, "{reply:?}");
    assert_eq!((reply.width, reply.height), (w, h));
    assert_eq!(reply.compute_device, "synthetic-birefnet");
    assert!(reply.non_zero_pixels > 0);
    let bi_png = std::fs::read(&out_bi).unwrap();

    // Vision の合成マスクとは明確に異なるバイト列（別生成器として識別可能）
    let provider_vis = provider_with_args(&[WORKER_ARG]);
    let MlMaskOutcome::Generated(vis) = provider_vis
        .generate_mask(
            MlMaskRequest {
                generator: MlGenerator::Foreground,
                color_space: MlColorSpace::Srgb,
                width: w,
                height: h,
                rgba_premultiplied: rgba.clone(),
                staging_dir: staging.clone(),
            },
            &NoMonitor,
        )
        .unwrap()
    else {
        panic!("expected generated Vision mask");
    };
    assert_ne!(bi_png, vis.png_bytes);

    // 2. 子プロセスへ modelDir なし → ModelUnavailable (corrupt: false)、
    //    birefnet-lite.mlmodelc 欠損 → ModelUnavailable (corrupt: true)
    let missing_head = RequestHead {
        model_dir: None,
        output_path: out_bad.to_str().unwrap().to_string(),
        ..bi_head.clone()
    };
    let r_missing = run_worker_raw(&missing_head);
    assert_eq!(r_missing.status, ReplyStatus::Error);
    assert_eq!(r_missing.error_code, Some(WireErrorCode::ModelUnavailable));
    assert_eq!(r_missing.model_corrupt, Some(false));
    assert!(!out_bad.exists());

    let empty_model_dir = dir.path().join("empty-model-dir");
    std::fs::create_dir_all(&empty_model_dir).unwrap();
    let bad_bundle_head = RequestHead {
        model_dir: Some(empty_model_dir.to_str().unwrap().to_string()),
        output_path: out_bad.to_str().unwrap().to_string(),
        ..bi_head
    };
    let r_corrupt = run_worker_raw(&bad_bundle_head);
    assert_eq!(r_corrupt.status, ReplyStatus::Error);
    assert_eq!(r_corrupt.error_code, Some(WireErrorCode::ModelUnavailable));
    assert_eq!(r_corrupt.model_corrupt, Some(true));
    assert!(!out_bad.exists());

    // 3. 親 ProcessMlMaskProvider::generate_mask(BiRefNet) + MlModelManager：
    //    未導入 → ModelUnavailable { corrupt: false }
    let missing_mgr = Arc::new(MlModelManager::new(
        dir.path().join("missing-birefnet"),
        Arc::new(NoopModelDownloader),
        Arc::new(NoopModelCompiler),
    ));
    let p_missing = provider_with_args(&[WORKER_ARG]).with_ml_models(missing_mgr);
    assert!(p_missing.supports(MlGenerator::BiRefNet));
    let err = p_missing
        .generate_mask(
            MlMaskRequest {
                generator: MlGenerator::BiRefNet,
                color_space: MlColorSpace::Srgb,
                width: w,
                height: h,
                rgba_premultiplied: rgba.clone(),
                staging_dir: staging.clone(),
            },
            &NoMonitor,
        )
        .unwrap_err();
    assert!(
        matches!(err, MlWorkerError::ModelUnavailable { corrupt: false, .. }),
        "{err:?}"
    );

    // 4. 破損モデル（領収書・サイズ不一致）→ ModelUnavailable { corrupt: true }
    let corrupt_mgr = install_fake_birefnet_bundle(&models_dir);
    let digest = model_manifest(MlModelId::BiRefNet).manifest_digest();
    let target_dir = models_dir
        .join(MlModelId::BiRefNet.slug())
        .join(&digest[..16]);
    std::fs::remove_file(
        target_dir
            .join(kura_core::ml_worker::birefnet::BIREFNET_BUNDLE_NAME)
            .join("weights/weight.bin"),
    )
    .unwrap();
    let p_corrupt = provider_with_args(&[WORKER_ARG]).with_ml_models(corrupt_mgr);
    let err = p_corrupt
        .generate_mask(
            MlMaskRequest {
                generator: MlGenerator::BiRefNet,
                color_space: MlColorSpace::Srgb,
                width: w,
                height: h,
                rgba_premultiplied: rgba,
                staging_dir: staging,
            },
            &NoMonitor,
        )
        .unwrap_err();
    assert!(
        matches!(err, MlWorkerError::ModelUnavailable { corrupt: true, .. }),
        "{err:?}"
    );
}
