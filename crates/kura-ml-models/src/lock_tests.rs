//! Core ML モデル管理のクロスプロセス排他ロック協調テスト。

use std::collections::BTreeSet;
use std::fs;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use super::locks::{
    ModelMutationLock, model_lock_path, models_lock_path, try_acquire_model_exclusive_lock,
    try_acquire_models_exclusive_lock,
};
use super::manager::MlModelManager;
use super::manager_test_support::{
    FakeCompiler, FakeDownloader, ReleaseGuard, TEST_SYNC_TIMEOUT, install_fake_ready,
    install_fake_ready_any, make_tiny_pkg_manifest, make_tiny_precompiled_manifest,
    non_lock_entries,
};
use super::manifest::{MlModelId, manifest};
use super::receipt::read_and_validate_receipt;
use super::transport::{ModelError, NoopModelCompiler, NoopModelDownloader};
use super::types::{InstallSource, MlModelStatus, ModelProgressPhase};

/// 1. 同一モデルのクロスプロセス同時導入拒否と導入完了後の一貫性・削除成功（PR #52 Codex P2 / ADR-296）。
#[test]
fn cross_process_same_model_install_blocks_concurrent_ops_and_finishes_cleanly() {
    let (tiny_m, manifest_bytes, weight_bytes) = make_tiny_pkg_manifest();
    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("models");

    let (start_tx, start_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let release_guard = ReleaseGuard::new(release_tx);
    let mut dl_a = FakeDownloader {
        on_start_tx: Some(Mutex::new(Some(start_tx))),
        on_release_rx: Some(Mutex::new(release_rx)),
        ..FakeDownloader::default()
    };
    dl_a.payloads
        .insert(tiny_m.files[0].url.to_string(), manifest_bytes);
    dl_a.payloads
        .insert(tiny_m.files[1].url.to_string(), weight_bytes);

    let mgr_a = Arc::new(MlModelManager::new(
        models_dir.clone(),
        Arc::new(dl_a),
        Arc::new(FakeCompiler::ok()),
    ));
    let mgr_b = Arc::new(MlModelManager::new(
        models_dir.clone(),
        Arc::new(NoopModelDownloader),
        Arc::new(FakeCompiler::ok()),
    ));

    let mgr_a_bg = Arc::clone(&mgr_a);
    let t = std::thread::spawn(move || {
        mgr_a_bg.execute_download_manifest_body(&tiny_m, 10, &AtomicBool::new(false), &mut |_| {})
    });

    // Manager A が ModelMutationLock（Level 1 SH + Level 2 EX）を保持してダウンロードに入ったことを確認
    start_rx
        .recv_timeout(TEST_SYNC_TIMEOUT)
        .expect("Manager A did not enter download_file in time");

    // Manager B からの同一モデル操作（delete / import_local / download / reserved download / inference lease / deep verify）はすべて即 Busy
    assert!(matches!(
        mgr_b.delete(MlModelId::Lama),
        Err(ModelError::Busy(_))
    ));
    assert!(matches!(
        mgr_b.import_local(MlModelId::Lama, dir.path()),
        Err(ModelError::Busy(_))
    ));
    let mut dl_phases = Vec::new();
    assert!(matches!(
        mgr_b.download(MlModelId::Lama, |ev| dl_phases.push(ev.phase)),
        Err(ModelError::Busy(_))
    ));
    assert_eq!(dl_phases, vec![ModelProgressPhase::Failed]);
    assert!(mgr_b.last_error(MlModelId::Lama).is_some());

    // reserve_download はプロセス内予約＋ディスク不作成を保ち、run_reserved_download でクロスプロセス Busy → Failed 終端を通知する
    let resv = mgr_b.reserve_download(MlModelId::Lama).unwrap();
    let mut resv_phases = Vec::new();
    assert!(matches!(
        mgr_b.run_reserved_download(resv, |ev| resv_phases.push(ev.phase)),
        Err(ModelError::Busy(_))
    ));
    assert_eq!(resv_phases, vec![ModelProgressPhase::Failed]);
    assert!(mgr_b.last_error(MlModelId::Lama).is_some());

    // <slug> 未作成でも既存ロックファイルの排他保持を検知して NotInstalled ではなく Busy を返す
    assert!(!models_dir.join(MlModelId::Lama.slug()).exists());
    assert!(matches!(
        mgr_b.acquire_inference_lease_cancellable(MlModelId::Lama, None),
        Err(ModelError::Busy(_))
    ));
    assert!(matches!(
        mgr_b.verify_installed_deep(MlModelId::Lama),
        Err(ModelError::Busy(_))
    ));

    // Manager A の導入を完了させる
    release_guard.release();
    let receipt = t.join().unwrap().unwrap();
    assert_eq!(receipt.source, InstallSource::Download);

    // 導入完了後は Manager B から整合検証・削除ともに正常成功し、ロックファイルは unlink されない
    mgr_b.verify_installed_deep_manifest(&tiny_m).unwrap();
    let target = mgr_b.install_target_dir(&tiny_m);
    assert!(read_and_validate_receipt(&models_dir, &target, &tiny_m).is_ok());

    mgr_b.delete(MlModelId::Lama).unwrap();
    assert!(non_lock_entries(&models_dir).is_empty());
    assert!(models_lock_path(&models_dir).is_file());
    assert!(model_lock_path(&models_dir, MlModelId::Lama).is_file());
}

/// 2. 既存導入済みモデルに対する変更ロックが別プロセスの delete/import/download から既存導入を保護すること。
#[test]
fn cross_process_mutation_lock_protects_existing_installation() {
    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("models");
    let (start_tx, start_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let release_guard = ReleaseGuard::new(release_tx);

    let mgr_a = Arc::new(MlModelManager::new(
        models_dir.clone(),
        Arc::new(FakeDownloader {
            on_start_tx: Some(Mutex::new(Some(start_tx))),
            on_release_rx: Some(Mutex::new(release_rx)),
            ..FakeDownloader::default()
        }),
        Arc::new(FakeCompiler::ok()),
    ));
    let mgr_b = Arc::new(MlModelManager::new(
        models_dir.clone(),
        Arc::new(NoopModelDownloader),
        Arc::new(FakeCompiler::ok()),
    ));

    let before = install_fake_ready(&mgr_a, MlModelId::Lama);
    mgr_b.verify_installed_deep(MlModelId::Lama).unwrap();

    // Manager A が既存 Lama の再ダウンロードを開始して Level 2 EX を保持する
    let mgr_a_bg = Arc::clone(&mgr_a);
    let t = std::thread::spawn(move || mgr_a_bg.download(MlModelId::Lama, |_| {}));
    start_rx
        .recv_timeout(TEST_SYNC_TIMEOUT)
        .expect("Manager A did not enter download_file in time");

    assert!(matches!(
        mgr_b.delete(MlModelId::Lama),
        Err(ModelError::Busy(_))
    ));
    assert!(matches!(
        mgr_b.import_local(MlModelId::Lama, dir.path()),
        Err(ModelError::Busy(_))
    ));
    assert!(matches!(
        mgr_b.download(MlModelId::Lama, |_| {}),
        Err(ModelError::Busy(_))
    ));
    assert!(matches!(
        mgr_b.acquire_inference_lease(MlModelId::Lama),
        Err(ModelError::Busy(_))
    ));
    assert!(matches!(
        mgr_b.verify_installed_deep(MlModelId::Lama),
        Err(ModelError::Busy(_))
    ));

    // Manager A をキャンセルして解放すると既存導入は 100% そのまま残っている
    assert!(mgr_a.cancel(MlModelId::Lama));
    release_guard.release();
    assert!(matches!(t.join().unwrap(), Err(ModelError::Canceled)));

    match mgr_b.status(MlModelId::Lama) {
        MlModelStatus::Ready {
            installed_at,
            size_bytes,
            ..
        } => {
            assert_eq!(installed_at, before.installed_at);
            assert_eq!(size_bytes, before.size_bytes);
        }
        other => panic!("existing install should remain intact, got {other:?}"),
    }
    mgr_b.verify_installed_deep(MlModelId::Lama).unwrap();
    let lease = mgr_b.acquire_inference_lease(MlModelId::Lama).unwrap();
    drop(lease);
}

/// 3. 別モデル同士の並列性：Manager A が Lama 導入中に Manager B が BiRefNet / Sam2 の導入・推論リース・削除をブロックなしで完遂できること。
#[test]
fn cross_process_different_models_operate_in_parallel_without_blocking() {
    let (tiny_lama, manifest_bytes, weight_bytes) = make_tiny_pkg_manifest();
    let (tiny_birefnet, cm_bytes, mil_bytes, w_bytes) = make_tiny_precompiled_manifest();

    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("models");

    // BiRefNet ローカルソースを用意
    let birefnet_src = tempfile::tempdir().unwrap();
    fs::create_dir_all(birefnet_src.path().join("pre.mlmodelc/weights")).unwrap();
    fs::write(
        birefnet_src.path().join("pre.mlmodelc/coremldata.bin"),
        &cm_bytes,
    )
    .unwrap();
    fs::write(
        birefnet_src.path().join("pre.mlmodelc/model.mil"),
        &mil_bytes,
    )
    .unwrap();
    fs::write(
        birefnet_src.path().join("pre.mlmodelc/weights/weight.bin"),
        &w_bytes,
    )
    .unwrap();

    let (start_tx, start_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let release_guard = ReleaseGuard::new(release_tx);
    let mut dl_a = FakeDownloader {
        on_start_tx: Some(Mutex::new(Some(start_tx))),
        on_release_rx: Some(Mutex::new(release_rx)),
        ..FakeDownloader::default()
    };
    dl_a.payloads
        .insert(tiny_lama.files[0].url.to_string(), manifest_bytes);
    dl_a.payloads
        .insert(tiny_lama.files[1].url.to_string(), weight_bytes);

    let mgr_a = Arc::new(MlModelManager::new(
        models_dir.clone(),
        Arc::new(dl_a),
        Arc::new(FakeCompiler::ok()),
    ));
    let mgr_b = Arc::new(MlModelManager::new(
        models_dir.clone(),
        Arc::new(NoopModelDownloader),
        Arc::new(FakeCompiler::ok()),
    ));

    // Sam2 を事前導入しておく（Lama 導入中の並列推論リース＆削除確認用）
    install_fake_ready(&mgr_b, MlModelId::Sam2);

    let mgr_a_bg = Arc::clone(&mgr_a);
    let t = std::thread::spawn(move || {
        mgr_a_bg.execute_download_manifest_body(&tiny_lama, 1, &AtomicBool::new(false), &mut |_| {})
    });
    start_rx
        .recv_timeout(TEST_SYNC_TIMEOUT)
        .expect("Manager A did not enter download_file in time");

    // Manager A が Lama の Level 1 SH + Level 2 EX(Lama) を保持したまま、
    // Manager B は BiRefNet のローカル導入・深部検証・削除、および Sam2 の推論リース・削除を即座に完遂できる
    let rec = mgr_b
        .import_local_manifest(&tiny_birefnet, birefnet_src.path(), |_| {})
        .unwrap();
    assert_eq!(rec.source, InstallSource::LocalImport);
    mgr_b
        .verify_installed_deep_manifest(&tiny_birefnet)
        .unwrap();
    mgr_b.delete(MlModelId::BiRefNet).unwrap();
    assert!(!models_dir.join(MlModelId::BiRefNet.slug()).exists());

    let sam_lease = mgr_b.acquire_inference_lease(MlModelId::Sam2).unwrap();
    assert_eq!(sam_lease.model_id(), MlModelId::Sam2);
    drop(sam_lease);
    mgr_b.delete(MlModelId::Sam2).unwrap();
    assert!(!models_dir.join(MlModelId::Sam2.slug()).exists());

    // Manager A の Lama 導入を完了させて整合検証
    release_guard.release();
    t.join().unwrap().unwrap();
    mgr_b.verify_installed_deep_manifest(&tiny_lama).unwrap();
}

/// 4. クロスプロセス `ModelInferenceLease` の共有・変更排他・掃除時モデル別スキップ・未存在時ディスク不作成・深部検証競合。
#[test]
fn cross_process_inference_lease_blocks_mutations_and_skips_only_leased_model_in_cleanup() {
    // 4a. models_dir 不在時は NotInstalled を返し、models_dir もロックファイルも作成しない
    let empty_dir = tempfile::tempdir().unwrap();
    let nonexistent_models = empty_dir.path().join("missing-models");
    let mgr_empty = Arc::new(MlModelManager::new(
        nonexistent_models.clone(),
        Arc::new(NoopModelDownloader),
        Arc::new(NoopModelCompiler),
    ));
    assert!(matches!(
        mgr_empty.acquire_inference_lease_cancellable(MlModelId::Lama, None),
        Err(ModelError::NotInstalled(_))
    ));
    assert!(!nonexistent_models.exists());
    assert!(matches!(
        mgr_empty.verify_installed_deep(MlModelId::Lama),
        Err(ModelError::NotInstalled(_))
    ));
    assert!(!nonexistent_models.exists());
    mgr_empty.delete(MlModelId::Lama).unwrap();
    assert!(!nonexistent_models.exists());

    // 4b. 共有推論リースと変更排他・cleanup_stale_staging のモデル別スキップ
    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("models");
    let mgr_a = Arc::new(MlModelManager::new(
        models_dir.clone(),
        Arc::new(NoopModelDownloader),
        Arc::new(FakeCompiler::ok()),
    ));
    let mgr_b = Arc::new(MlModelManager::new(
        models_dir.clone(),
        Arc::new(NoopModelDownloader),
        Arc::new(FakeCompiler::ok()),
    ));

    install_fake_ready(&mgr_a, MlModelId::Lama);
    install_fake_ready_any(&mgr_a, MlModelId::BiRefNet);

    // models_dir は実在するが未導入の Sam2 に対してロックファイルを無駄に作らず NotInstalled を返す
    assert!(matches!(
        mgr_b.acquire_inference_lease_cancellable(MlModelId::Sam2, None),
        Err(ModelError::NotInstalled(_))
    ));
    assert!(!model_lock_path(&models_dir, MlModelId::Sam2).exists());

    // Manager A と Manager B が同時に Lama の ModelInferenceLease を取得できる（Level 2 SH 共存）
    let lease_a = mgr_a.acquire_inference_lease(MlModelId::Lama).unwrap();
    let lease_b = mgr_b.acquire_inference_lease(MlModelId::Lama).unwrap();
    assert!(mgr_b.verify_installed_deep(MlModelId::Lama).is_ok());

    // 両方保持中、および lease_a 解放後も lease_b 保持中は別マネージャからの変更がすべて Busy
    assert!(matches!(
        mgr_b.delete(MlModelId::Lama),
        Err(ModelError::Busy(_))
    ));
    drop(lease_a);
    assert!(matches!(
        mgr_a.delete(MlModelId::Lama),
        Err(ModelError::Busy(_))
    ));
    assert!(matches!(
        mgr_a.import_local(MlModelId::Lama, dir.path()),
        Err(ModelError::Busy(_))
    ));
    assert!(matches!(
        mgr_a.download(MlModelId::Lama, |_| {}),
        Err(ModelError::Busy(_))
    ));

    // リース中の Lama に残骸を置き、未リースの BiRefNet にはクラッシュ途中の .old-* と .tmp-*、ルートにも .tmp-* を置く
    let root_stale = models_dir.join(".tmp-stale-root-1");
    fs::create_dir_all(&root_stale).unwrap();

    let lama_slug = models_dir.join(MlModelId::Lama.slug());
    let lama_tmp = lama_slug.join(".tmp-lama-inner");
    let lama_old = lama_slug.join(".old-999-1");
    fs::create_dir_all(&lama_tmp).unwrap();
    fs::create_dir_all(&lama_old).unwrap();

    let birefnet_m = manifest(MlModelId::BiRefNet);
    let birefnet_slug = models_dir.join(MlModelId::BiRefNet.slug());
    let birefnet_target = mgr_a.install_target_dir(birefnet_m);
    let birefnet_old = birefnet_slug.join(".old-888-1");
    let birefnet_tmp = birefnet_slug.join(".tmp-birefnet-inner");
    fs::rename(&birefnet_target, &birefnet_old).unwrap();
    fs::create_dir_all(&birefnet_tmp).unwrap();

    // cleanup_stale_staging はルート .tmp-* と未リース BiRefNet を掃除・復元しつつ、リース中の Lama のみスキップする
    let cleaned = mgr_a.cleanup_stale_staging();
    assert_eq!(cleaned, 2);
    assert!(!root_stale.exists());
    assert!(
        lama_tmp.is_dir() && lama_old.is_dir(),
        "リース中モデル配下の残骸には一切触れないこと"
    );
    assert!(!birefnet_tmp.exists());
    assert!(
        birefnet_target.is_dir() && !birefnet_old.exists(),
        "未リースモデルの有効 .old-* は復元されること"
    );
    assert!(matches!(
        mgr_a.status(MlModelId::BiRefNet),
        MlModelStatus::Ready { .. }
    ));

    // Lama のリース解放後は Lama の残骸も正常に掃除される
    drop(lease_b);
    assert_eq!(mgr_a.cleanup_stale_staging(), 2);
    assert!(!lama_tmp.exists() && !lama_old.exists());

    // 他マネージャ相当が Level 2 EX を保持している間、verify_installed_deep は即 Busy を返す
    let held_excl = try_acquire_model_exclusive_lock(&models_dir, MlModelId::Lama).unwrap();
    assert!(matches!(
        mgr_b.verify_installed_deep(MlModelId::Lama),
        Err(ModelError::Busy(_))
    ));
    drop(held_excl);
    mgr_b.verify_installed_deep(MlModelId::Lama).unwrap();
}

/// 5. Level 1 排他ロック競合時に `download` / `import_local_with_progress` / `delete_with_progress` のすべてが
///    確実にポーリングループへ入った後で `cancel()` および `cancel_all()` へ即応し、`Canceled` 終端イベントを通知すること。
#[test]
fn level1_exclusive_contention_responds_promptly_to_cancel_and_times_out_to_busy() {
    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("models");
    let import_src = dir.path().join("import_src");
    fs::create_dir_all(&import_src).unwrap();

    let (wb_tx, wb_rx) = mpsc::channel::<MlModelId>();
    let mut mgr_inner = MlModelManager::new(
        models_dir.clone(),
        Arc::new(NoopModelDownloader),
        Arc::new(NoopModelCompiler),
    );
    mgr_inner.l1_would_block_hook = Some(Arc::new(move |id| {
        let _ = wb_tx.send(id);
    }));
    let mgr = Arc::new(mgr_inner);
    mgr.ensure_models_dir().unwrap();

    // 他プロセスの cleanup_stale_staging を模擬して Level 1 (.kura-models.lock) の排他ロックを保持
    let held_l1_excl = try_acquire_models_exclusive_lock(&models_dir).unwrap();

    let wait_all_entered_poll = |rx: &mpsc::Receiver<MlModelId>| {
        let mut seen = BTreeSet::new();
        let deadline = std::time::Instant::now() + TEST_SYNC_TIMEOUT;
        while seen.len() < 3 {
            let rem = deadline
                .checked_duration_since(std::time::Instant::now())
                .expect("workers did not enter Level 1 WouldBlock poll loop in time");
            let id = rx
                .recv_timeout(rem)
                .expect("workers did not enter Level 1 WouldBlock poll loop in time");
            seen.insert(id);
        }
        assert_eq!(
            seen,
            BTreeSet::from([MlModelId::Lama, MlModelId::Sam2, MlModelId::BiRefNet])
        );
    };

    // 5a. 個別 cancel() で download / import_local_with_progress / delete_with_progress の全 3 操作が即応すること
    let dl_phases = Arc::new(Mutex::new(Vec::new()));
    let imp_phases = Arc::new(Mutex::new(Vec::new()));
    let del_phases = Arc::new(Mutex::new(Vec::new()));

    let mgr_dl = Arc::clone(&mgr);
    let dl_phases_bg = Arc::clone(&dl_phases);
    let t_dl = std::thread::spawn(move || {
        mgr_dl.download(MlModelId::Lama, move |ev| {
            dl_phases_bg.lock().unwrap().push(ev.phase);
        })
    });

    let mgr_imp = Arc::clone(&mgr);
    let imp_src_bg = import_src.clone();
    let imp_phases_bg = Arc::clone(&imp_phases);
    let t_imp = std::thread::spawn(move || {
        mgr_imp.import_local_with_progress(MlModelId::Sam2, &imp_src_bg, move |ev| {
            imp_phases_bg.lock().unwrap().push(ev.phase);
        })
    });

    let mgr_del = Arc::clone(&mgr);
    let del_phases_bg = Arc::clone(&del_phases);
    let t_del = std::thread::spawn(move || {
        mgr_del.delete_with_progress(MlModelId::BiRefNet, move |ev| {
            del_phases_bg.lock().unwrap().push(ev.phase);
        })
    });

    wait_all_entered_poll(&wb_rx);

    let cancel_start = std::time::Instant::now();
    assert!(mgr.cancel(MlModelId::Lama));
    assert!(mgr.cancel(MlModelId::Sam2));
    assert!(mgr.cancel(MlModelId::BiRefNet));

    let dl_res = t_dl.join().unwrap();
    let imp_res = t_imp.join().unwrap();
    let del_res = t_del.join().unwrap();
    let cancel_elapsed = cancel_start.elapsed();

    assert!(
        cancel_elapsed < Duration::from_secs(1),
        "Level 1 ポーリング中の個別キャンセル応答が遅すぎます: {cancel_elapsed:?}"
    );
    assert!(matches!(dl_res, Err(ModelError::Canceled)), "{dl_res:?}");
    assert!(matches!(imp_res, Err(ModelError::Canceled)), "{imp_res:?}");
    assert!(matches!(del_res, Err(ModelError::Canceled)), "{del_res:?}");
    assert_eq!(
        dl_phases.lock().unwrap().as_slice(),
        &[ModelProgressPhase::Canceled]
    );
    assert_eq!(
        imp_phases.lock().unwrap().as_slice(),
        &[ModelProgressPhase::Canceled]
    );
    assert_eq!(
        del_phases.lock().unwrap().as_slice(),
        &[ModelProgressPhase::Canceled]
    );
    assert!(mgr.last_error(MlModelId::Lama).is_none());
    assert!(mgr.last_error(MlModelId::Sam2).is_none());
    assert!(mgr.last_error(MlModelId::BiRefNet).is_none());

    // 5b. cancel_all() でも全 3 操作がポーリング待機から即応して Canceled で終了すること
    let dl2_phases = Arc::new(Mutex::new(Vec::new()));
    let imp2_phases = Arc::new(Mutex::new(Vec::new()));
    let del2_phases = Arc::new(Mutex::new(Vec::new()));

    let mgr_dl2 = Arc::clone(&mgr);
    let dl2_bg = Arc::clone(&dl2_phases);
    let t_dl2 = std::thread::spawn(move || {
        mgr_dl2.download(MlModelId::Lama, move |ev| {
            dl2_bg.lock().unwrap().push(ev.phase);
        })
    });

    let mgr_imp2 = Arc::clone(&mgr);
    let imp2_bg = Arc::clone(&imp2_phases);
    let t_imp2 = std::thread::spawn(move || {
        mgr_imp2.import_local_with_progress(MlModelId::Sam2, &import_src, move |ev| {
            imp2_bg.lock().unwrap().push(ev.phase);
        })
    });

    let mgr_del2 = Arc::clone(&mgr);
    let del2_bg = Arc::clone(&del2_phases);
    let t_del2 = std::thread::spawn(move || {
        mgr_del2.delete_with_progress(MlModelId::BiRefNet, move |ev| {
            del2_bg.lock().unwrap().push(ev.phase);
        })
    });

    wait_all_entered_poll(&wb_rx);

    let cancel_all_start = std::time::Instant::now();
    mgr.cancel_all();
    assert!(matches!(t_dl2.join().unwrap(), Err(ModelError::Canceled)));
    assert!(matches!(t_imp2.join().unwrap(), Err(ModelError::Canceled)));
    assert!(matches!(t_del2.join().unwrap(), Err(ModelError::Canceled)));
    let cancel_all_elapsed = cancel_all_start.elapsed();
    assert!(
        cancel_all_elapsed < Duration::from_secs(1),
        "Level 1 ポーリング中の cancel_all 応答が遅すぎます: {cancel_all_elapsed:?}"
    );
    assert_eq!(
        dl2_phases.lock().unwrap().as_slice(),
        &[ModelProgressPhase::Canceled]
    );
    assert_eq!(
        imp2_phases.lock().unwrap().as_slice(),
        &[ModelProgressPhase::Canceled]
    );
    assert_eq!(
        del2_phases.lock().unwrap().as_slice(),
        &[ModelProgressPhase::Canceled]
    );
    assert!(mgr.last_error(MlModelId::Lama).is_none());
    assert!(mgr.last_error(MlModelId::Sam2).is_none());
    assert!(mgr.last_error(MlModelId::BiRefNet).is_none());

    // タイムアウト超過時は Busy で返ることも検証
    let timeout_err = ModelMutationLock::acquire_with_timeout(
        &models_dir,
        MlModelId::Sam2,
        &AtomicBool::new(false),
        Duration::from_millis(50),
    )
    .err()
    .unwrap();
    assert!(
        matches!(timeout_err, ModelError::Busy(_)),
        "{timeout_err:?}"
    );

    drop(held_l1_excl);
    // 解放後は即時取得できる
    let lock =
        ModelMutationLock::acquire(&models_dir, MlModelId::Sam2, &AtomicBool::new(false)).unwrap();
    drop(lock);
}

/// 6. ロックファイルのシンボリックリンク・FIFO・ディレクトリ・ソケット拒否（`O_NOFOLLOW | O_NONBLOCK`）と
///    `.kura-model-*.lock` 共存下でのクラッシュ復元。
#[test]
fn lock_files_reject_symlinks_fifos_and_dirs_and_preserve_crash_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("models");
    let mgr = Arc::new(MlModelManager::new(
        models_dir.clone(),
        Arc::new(NoopModelDownloader),
        Arc::new(NoopModelCompiler),
    ));
    mgr.ensure_models_dir().unwrap();
    let decoy = dir.path().join("decoy.txt");
    fs::write(&decoy, b"decoy").unwrap();

    let l1_lock = models_lock_path(&models_dir);
    let l2_lama = model_lock_path(&models_dir, MlModelId::Lama);

    // 6a. Level 2 シンボリックリンク（実在先・壊れたリンク両方）を全操作が Invalid 拒否
    std::os::unix::fs::symlink(&decoy, &l2_lama).unwrap();
    assert!(matches!(
        mgr.download(MlModelId::Lama, |_| {}),
        Err(ModelError::Invalid(_))
    ));
    assert!(matches!(
        mgr.import_local(MlModelId::Lama, dir.path()),
        Err(ModelError::Invalid(_))
    ));
    assert!(matches!(
        mgr.delete(MlModelId::Lama),
        Err(ModelError::Invalid(_))
    ));
    assert!(matches!(
        mgr.acquire_inference_lease(MlModelId::Lama),
        Err(ModelError::Invalid(_))
    ));
    assert!(matches!(
        mgr.verify_installed_deep(MlModelId::Lama),
        Err(ModelError::Invalid(_))
    ));
    fs::remove_file(&l2_lama).unwrap();

    std::os::unix::fs::symlink(dir.path().join("nonexistent-target"), &l2_lama).unwrap();
    assert!(matches!(
        mgr.delete(MlModelId::Lama),
        Err(ModelError::Invalid(_))
    ));
    assert!(matches!(
        mgr.acquire_inference_lease(MlModelId::Lama),
        Err(ModelError::Invalid(_))
    ));
    fs::remove_file(&l2_lama).unwrap();

    // 6b. Level 1 シンボリックリンク拒否（cleanup_stale_staging も追従せず 0 を返す）
    let _ = fs::remove_file(&l1_lock);
    std::os::unix::fs::symlink(&decoy, &l1_lock).unwrap();
    let stale_tmp = models_dir.join(".tmp-should-not-clean");
    fs::create_dir_all(&stale_tmp).unwrap();
    assert!(matches!(
        mgr.download(MlModelId::Sam2, |_| {}),
        Err(ModelError::Invalid(_))
    ));
    assert!(matches!(
        mgr.delete(MlModelId::Sam2),
        Err(ModelError::Invalid(_))
    ));
    assert_eq!(mgr.cleanup_stale_staging(), 0);
    assert!(stale_tmp.is_dir());
    fs::remove_file(&l1_lock).unwrap();
    fs::remove_dir(&stale_tmp).unwrap();

    // 6c. ディレクトリにすり替えたロックファイルを Invalid 拒否
    fs::create_dir(&l2_lama).unwrap();
    assert!(matches!(
        mgr.delete(MlModelId::Lama),
        Err(ModelError::Invalid(_))
    ));
    assert!(matches!(
        mgr.acquire_inference_lease(MlModelId::Lama),
        Err(ModelError::Invalid(_))
    ));
    fs::remove_dir(&l2_lama).unwrap();

    // 6d. Unix ドメインソケットにすり替えたロックファイルをブロックせず Invalid 拒否
    //     ($TMPDIR 長に依存せず macOS の sun_path 104 バイト上限に抵触しないよう /tmp 直下を使用)
    let sock_dir = tempfile::tempdir_in("/tmp").unwrap();
    let sock_models = sock_dir.path().join("m");
    let sock_mgr = Arc::new(MlModelManager::new(
        sock_models.clone(),
        Arc::new(NoopModelDownloader),
        Arc::new(NoopModelCompiler),
    ));
    sock_mgr.ensure_models_dir().unwrap();
    let sock_l2 = model_lock_path(&sock_models, MlModelId::Lama);
    let _sock = std::os::unix::net::UnixListener::bind(&sock_l2).unwrap();
    assert!(matches!(
        sock_mgr.delete(MlModelId::Lama),
        Err(ModelError::Invalid(_))
    ));
    assert!(matches!(
        sock_mgr.acquire_inference_lease(MlModelId::Lama),
        Err(ModelError::Invalid(_))
    ));
    drop(_sock);
    fs::remove_file(&sock_l2).unwrap();

    // 6e. FIFO（名前付きパイプ）を O_NONBLOCK でブロックせず即座に Invalid 拒否（Level 1 / Level 2 双方）
    let mkfifo_status = std::process::Command::new("mkfifo")
        .arg(&l2_lama)
        .status()
        .unwrap();
    assert!(mkfifo_status.success());
    assert!(matches!(
        mgr.delete(MlModelId::Lama),
        Err(ModelError::Invalid(_))
    ));
    assert!(matches!(
        mgr.acquire_inference_lease(MlModelId::Lama),
        Err(ModelError::Invalid(_))
    ));
    assert!(matches!(
        mgr.verify_installed_deep(MlModelId::Lama),
        Err(ModelError::Invalid(_))
    ));
    fs::remove_file(&l2_lama).unwrap();

    let _ = fs::remove_file(&l1_lock);
    let mkfifo_l1 = std::process::Command::new("mkfifo")
        .arg(&l1_lock)
        .status()
        .unwrap();
    assert!(mkfifo_l1.success());
    assert!(matches!(
        mgr.download(MlModelId::Sam2, |_| {}),
        Err(ModelError::Invalid(_))
    ));
    assert_eq!(mgr.cleanup_stale_staging(), 0);
    fs::remove_file(&l1_lock).unwrap();

    // 6f. .kura-models.lock と .kura-model-*.lock が共存した状態で .old-* 復元＋.tmp-* 掃除が正常動作し、
    //     両ロックファイルは unlink されないこと
    install_fake_ready(&mgr, MlModelId::Lama);
    let lease = mgr.acquire_inference_lease(MlModelId::Lama).unwrap();
    drop(lease);
    assert!(l2_lama.is_file());

    let m = manifest(MlModelId::Lama);
    let target = mgr.install_target_dir(m);
    let slug_dir = models_dir.join(MlModelId::Lama.slug());
    let old_backup = slug_dir.join(".old-55555-1");
    let root_tmp = models_dir.join(".tmp-coreml-lama-1-55555-1");
    let slug_tmp = slug_dir.join(".tmp-inner-55555-2");
    fs::rename(&target, &old_backup).unwrap();
    fs::create_dir_all(&root_tmp).unwrap();
    fs::create_dir_all(&slug_tmp).unwrap();

    let cleaned = mgr.cleanup_stale_staging();
    assert_eq!(cleaned, 2);
    assert!(target.is_dir() && !old_backup.exists());
    assert!(!root_tmp.exists() && !slug_tmp.exists());
    assert!(matches!(
        mgr.status(MlModelId::Lama),
        MlModelStatus::Ready { .. }
    ));
    mgr.verify_installed_deep(MlModelId::Lama).unwrap();
    assert!(l1_lock.is_file());
    assert!(l2_lama.is_file());

    // 6g. models_dir 自体がシンボリックリンクのときはロックファイルを開く前に Invalid 拒否（cleanup は 0）
    let link_models = dir.path().join("symlink-models");
    std::os::unix::fs::symlink(&models_dir, &link_models).unwrap();
    let link_mgr = Arc::new(MlModelManager::new(
        link_models,
        Arc::new(NoopModelDownloader),
        Arc::new(NoopModelCompiler),
    ));
    assert!(matches!(
        link_mgr.acquire_inference_lease(MlModelId::Lama),
        Err(ModelError::Invalid(_))
    ));
    assert!(matches!(
        link_mgr.verify_installed_deep(MlModelId::Lama),
        Err(ModelError::Invalid(_))
    ));
    assert!(matches!(
        link_mgr.download(MlModelId::Lama, |_| {}),
        Err(ModelError::Invalid(_))
    ));
    assert!(matches!(
        link_mgr.delete(MlModelId::Lama),
        Err(ModelError::Invalid(_))
    ));
    assert_eq!(link_mgr.cleanup_stale_staging(), 0);
}
