//! Core ML モデル管理のダウンロード・ローカル読込・検証・掃除・削除テスト。

use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use super::fs_ops::{copy_file_with_sha256, hash_directory_tree_cancellable, safe_join_rel};
use super::locks::{
    MODELS_LOCK_MAX_WAIT, acquire_models_shared_lock_cancellable, try_acquire_models_exclusive_lock,
};
use super::manager::MlModelManager;
use super::manager_test_support::{
    FakeCompiler, FakeDownloader, ReleaseGuard, TEST_SYNC_TIMEOUT, install_fake_ready,
    make_tiny_pkg_manifest, make_tiny_precompiled_manifest, non_lock_entries,
};
use super::manifest::{MlModelId, manifest};
use super::receipt::{RECEIPT_FILE, read_and_validate_receipt};
use super::transport::{ModelError, NoopModelCompiler, NoopModelDownloader};
use super::types::{InstallSource, InstalledReceipt, MlModelStatus, ModelProgressPhase};

#[test]
fn sha256_mismatch_aborts_and_leaves_zero_temp_files() {
    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("models");
    let m = manifest(MlModelId::BiRefNet);
    let mut dl = FakeDownloader::default();
    dl.payloads.insert(
        m.files[0].url.to_string(),
        vec![0xAA; m.files[0].size_bytes as usize],
    );

    let mgr = MlModelManager::new(
        models_dir.clone(),
        Arc::new(dl),
        Arc::new(FakeCompiler::ok()),
    );
    let mut phases = Vec::new();
    let err = mgr
        .download(MlModelId::BiRefNet, |ev| phases.push(ev.phase))
        .unwrap_err();
    assert!(matches!(err, ModelError::DigestMismatch { .. }), "{err:?}");
    assert_eq!(mgr.status(MlModelId::BiRefNet), MlModelStatus::NotInstalled);
    assert!(phases.contains(&ModelProgressPhase::Failed));
    assert!(mgr.last_error(MlModelId::BiRefNet).is_some());
    assert!(non_lock_entries(&models_dir).is_empty());
}

#[test]
fn oversize_download_is_rejected_and_cleaned_up() {
    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("models");
    let m = manifest(MlModelId::Lama);
    let dl = FakeDownloader {
        oversize_url: Some(m.files[0].url.to_string()),
        ..FakeDownloader::default()
    };
    let mgr = MlModelManager::new(
        models_dir.clone(),
        Arc::new(dl),
        Arc::new(FakeCompiler::ok()),
    );
    let err = mgr.download(MlModelId::Lama, |_| {}).unwrap_err();
    assert!(matches!(err, ModelError::Limit(_)), "{err:?}");
    assert_eq!(mgr.status(MlModelId::Lama), MlModelStatus::NotInstalled);
    assert!(non_lock_entries(&models_dir).is_empty());
}

#[test]
fn mid_download_cancel_and_concurrent_download_rejection() {
    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("models");
    let (start_tx, start_rx) = mpsc::sync_channel(1);
    let dl = FakeDownloader {
        slow_ms: 5_000,
        on_start_tx: Some(Mutex::new(Some(start_tx))),
        ..FakeDownloader::default()
    };
    let mgr = Arc::new(MlModelManager::new(
        models_dir.clone(),
        Arc::new(dl),
        Arc::new(FakeCompiler::ok()),
    ));

    let mgr_bg = Arc::clone(&mgr);
    let t = std::thread::spawn(move || mgr_bg.download(MlModelId::Lama, |_| {}));

    start_rx
        .recv_timeout(TEST_SYNC_TIMEOUT)
        .expect("worker did not enter download_file in time");

    let dup = mgr.download(MlModelId::Lama, |_| {}).unwrap_err();
    assert!(matches!(dup, ModelError::Busy(_)), "{dup:?}");
    let del = mgr.delete(MlModelId::Lama).unwrap_err();
    assert!(matches!(del, ModelError::Busy(_)), "{del:?}");
    assert!(matches!(
        mgr.status(MlModelId::Lama),
        MlModelStatus::Downloading { .. }
    ));

    assert!(mgr.cancel(MlModelId::Lama));
    let res = t.join().unwrap();
    assert!(matches!(res, Err(ModelError::Canceled)), "{res:?}");
    assert_eq!(mgr.status(MlModelId::Lama), MlModelStatus::NotInstalled);
    assert!(non_lock_entries(&models_dir).is_empty());
}

#[test]
fn startup_cleanup_removes_stale_tmp_and_old_dirs_only() {
    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("models");
    let mgr = MlModelManager::new(
        models_dir.clone(),
        Arc::new(NoopModelDownloader),
        Arc::new(NoopModelCompiler),
    );
    let receipt = install_fake_ready(&mgr, MlModelId::Lama);
    assert_eq!(receipt.model_id, MlModelId::Lama.id());

    let stale1 = models_dir.join(".tmp-coreml-lama-1-999-1");
    let stale2 = models_dir.join(MlModelId::Lama.slug()).join(".old-999-2");
    fs::create_dir_all(&stale1).unwrap();
    fs::write(stale1.join("partial.bin"), b"123").unwrap();
    fs::create_dir_all(&stale2).unwrap();

    let cleaned = mgr.cleanup_stale_staging();
    assert_eq!(cleaned, 2);
    assert!(!stale1.exists());
    assert!(!stale2.exists());
    assert!(matches!(
        mgr.status(MlModelId::Lama),
        MlModelStatus::Ready { .. }
    ));
}

/// 2 段階置換（target -> .old-* の直後）でクラッシュしたとき `cleanup_stale_staging` が `.old-*` を
/// 削除せず `target` へ復元すること（Codex H3 / Claude L1）。
#[test]
fn startup_cleanup_restores_valid_old_backup_when_target_missing() {
    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("models");
    let mgr = MlModelManager::new(
        models_dir.clone(),
        Arc::new(NoopModelDownloader),
        Arc::new(NoopModelCompiler),
    );
    install_fake_ready(&mgr, MlModelId::Lama);
    let m = manifest(MlModelId::Lama);
    let target = mgr.install_target_dir(m);
    let slug_dir = models_dir.join(MlModelId::Lama.slug());
    let old_backup = slug_dir.join(".old-12345-1");
    // 置換途中でクラッシュした状態を再現：target を .old-* へ移動した直後
    fs::rename(&target, &old_backup).unwrap();
    assert_eq!(mgr.status(MlModelId::Lama), MlModelStatus::NotInstalled);

    let _cleaned = mgr.cleanup_stale_staging();
    assert!(target.is_dir(), "有効な .old-* が target へ復元されること");
    assert!(!old_backup.exists());
    assert!(matches!(
        mgr.status(MlModelId::Lama),
        MlModelStatus::Ready { .. }
    ));
}

/// 終端イベント受信時点で `ActiveGuard` および Level 1 / Level 2 の OS ロックが既に解放され、
/// `status()`・`reserve_download`・別マネージャからの Level 1 排他・Level 2 `delete` が即座に成功すること
/// （Gemini H1 / Codex M1 / Claude M1・PR #60 強化）。
#[test]
fn terminal_event_fires_after_active_guard_drop_so_status_and_reserve_succeed() {
    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("models");
    let m = manifest(MlModelId::BiRefNet);
    let mut dl = FakeDownloader::default();
    dl.payloads.insert(
        m.files[0].url.to_string(),
        vec![0x99; m.files[0].size_bytes as usize],
    );
    let mgr = Arc::new(MlModelManager::new(
        models_dir.clone(),
        Arc::new(dl),
        Arc::new(FakeCompiler::ok()),
    ));

    let resv = mgr.reserve_download(MlModelId::BiRefNet).unwrap();
    let expected_run_id = resv.run_id();
    let mgr_obs = Arc::clone(&mgr);
    let models_dir_obs = models_dir;
    let saw_terminal_unlocked = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&saw_terminal_unlocked);
    let err = mgr
        .run_reserved_download(resv, move |ev| {
            assert_eq!(ev.run_id, expected_run_id);
            if ev.phase == ModelProgressPhase::Failed {
                // ActiveGuard と ModelMutationLock（Level 1 / Level 2 OS ロック）が解放済みであること
                let l1_excl = try_acquire_models_exclusive_lock(&models_dir_obs)
                    .expect("Level 1 OS lock should already be released before terminal event");
                assert!(
                    l1_excl.is_some(),
                    "expected real Level 1 OS exclusive lock ownership"
                );
                drop(l1_excl);

                let mgr2 = MlModelManager::new(
                    models_dir_obs.clone(),
                    Arc::new(NoopModelDownloader),
                    Arc::new(NoopModelCompiler),
                );
                mgr2.delete(MlModelId::BiRefNet)
                    .expect("Level 2 OS lock should already be released before terminal event");

                assert_eq!(
                    mgr_obs.status(MlModelId::BiRefNet),
                    MlModelStatus::NotInstalled
                );
                let next_resv = mgr_obs.reserve_download(MlModelId::BiRefNet).unwrap();
                assert!(next_resv.run_id() > expected_run_id);
                drop(next_resv);
                flag.store(true, Ordering::Release);
            }
        })
        .unwrap_err();
    assert!(matches!(err, ModelError::DigestMismatch { .. }));
    assert!(saw_terminal_unlocked.load(Ordering::Acquire));
}

/// コンパイル中・コピー中キャンセルで配置されずステージングが完全掃除されること（Codex H2 / Gemini M3）。
#[test]
fn cancel_during_compile_and_local_copy_aborts_before_install() {
    let (tiny_m, manifest_bytes, weight_bytes) = make_tiny_pkg_manifest();
    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("models");

    // 1. コンパイル中に cancel が立った場合、finalize/rename せず Canceled + 残骸 0
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let mut dl = FakeDownloader::default();
    dl.payloads
        .insert(tiny_m.files[0].url.to_string(), manifest_bytes.clone());
    dl.payloads
        .insert(tiny_m.files[1].url.to_string(), weight_bytes.clone());
    let mgr = MlModelManager::new(
        models_dir.clone(),
        Arc::new(dl),
        Arc::new(FakeCompiler {
            fail: false,
            cancel_during: Some(Arc::clone(&cancel_flag)),
        }),
    );
    let err = mgr
        .execute_download_manifest_body(&tiny_m, 1, &cancel_flag, &mut |_| {})
        .unwrap_err();
    assert!(matches!(err, ModelError::Canceled), "{err:?}");
    assert!(!mgr.install_target_dir(&tiny_m).exists());
    assert!(non_lock_entries(&models_dir).is_empty());

    // 2. copy_file_with_sha256 中にキャンセル済みなら即 Canceled
    let src_dir = tempfile::tempdir().unwrap();
    let src_f = src_dir.path().join("src.bin");
    let dst_f = src_dir.path().join("dst.bin");
    fs::write(&src_f, &weight_bytes).unwrap();
    let pre_canceled = AtomicBool::new(true);
    let copy_err = copy_file_with_sha256(&src_f, &dst_f, weight_bytes.len() as u64, &pre_canceled)
        .unwrap_err();
    assert!(matches!(copy_err, ModelError::Canceled), "{copy_err:?}");
}

/// 重みファイル欠損・領収書サイズ不整合で `status()` が `Corrupt`、`acquire_inference_lease()` が拒否されること（H5）。
#[test]
fn missing_weights_rejects_inference_lease_and_marks_corrupt() {
    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("models");
    let mgr = Arc::new(MlModelManager::new(
        models_dir,
        Arc::new(NoopModelDownloader),
        Arc::new(FakeCompiler::ok()),
    ));
    install_fake_ready(&mgr, MlModelId::Lama);
    let path = mgr.resolve_installed(MlModelId::Lama).unwrap();
    // 初回リースは成功する
    let lease = mgr.acquire_inference_lease(MlModelId::Lama).unwrap();
    drop(lease);

    // weights/weight.bin を削除すると status()・acquire_inference_lease() ともに Corrupt 拒否
    fs::remove_file(path.join("LaMa512.mlmodelc/weights/weight.bin")).unwrap();
    assert!(matches!(
        mgr.status(MlModelId::Lama),
        MlModelStatus::Corrupt { .. }
    ));
    assert!(matches!(
        mgr.acquire_inference_lease(MlModelId::Lama),
        Err(ModelError::Corrupt(_))
    ));
}

/// 偽 `.mlmodelc` ローカル読込は拒否され、既存の正規 `Ready` 導入を壊さないこと（Gemini H4 / Codex H5）。
#[test]
fn unverified_mlmodelc_local_import_is_rejected_and_preserves_existing_ready() {
    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("models");
    let mgr = MlModelManager::new(
        models_dir,
        Arc::new(NoopModelDownloader),
        Arc::new(FakeCompiler::ok()),
    );
    let before = install_fake_ready(&mgr, MlModelId::Lama);

    // 任意の偽 LaMa512.mlmodelc フォルダをローカル読込に渡す
    let fake_src = tempfile::tempdir().unwrap();
    let fake_bundle = fake_src.path().join("LaMa512.mlmodelc");
    fs::create_dir_all(fake_bundle.join("weights")).unwrap();
    fs::write(fake_bundle.join("coremldata.bin"), b"evil").unwrap();
    fs::write(fake_bundle.join("model.mil"), b"evil").unwrap();
    fs::write(fake_bundle.join("weights/weight.bin"), b"evil").unwrap();

    let err = mgr.import_local(MlModelId::Lama, &fake_bundle).unwrap_err();
    assert!(matches!(err, ModelError::Invalid(_)), "{err:?}");
    // 既存の正規導入がそのまま保持されていること
    match mgr.status(MlModelId::Lama) {
        MlModelStatus::Ready {
            installed_at,
            size_bytes,
            ..
        } => {
            assert_eq!(installed_at, before.installed_at);
            assert_eq!(size_bytes, before.size_bytes);
        }
        other => panic!("existing install should remain Ready, got {other:?}"),
    }
    assert!(mgr.verify_installed_deep(MlModelId::Lama).is_ok());
}

/// 別マネージャ予約の拒否（Codex M4）と、他プロセスロック保持中に `.tmp-*` を消さないこと（Claude M10）。
#[test]
fn cross_manager_reservation_rejected_and_locked_models_dir_skips_cleanup() {
    let dir1 = tempfile::tempdir().unwrap();
    let dir2 = tempfile::tempdir().unwrap();
    let mgr1 = Arc::new(MlModelManager::new(
        dir1.path().join("models"),
        Arc::new(NoopModelDownloader),
        Arc::new(NoopModelCompiler),
    ));
    let mgr2 = Arc::new(MlModelManager::new(
        dir2.path().join("models"),
        Arc::new(NoopModelDownloader),
        Arc::new(NoopModelCompiler),
    ));

    let resv1 = mgr1.reserve_download(MlModelId::Lama).unwrap();
    assert!(matches!(
        mgr1.status(MlModelId::Lama),
        MlModelStatus::Downloading { .. }
    ));
    let err = mgr2.run_reserved_download(resv1, |_| {}).unwrap_err();
    assert!(matches!(err, ModelError::Invalid(_)), "{err:?}");
    // 拒否後、元の mgr1 の予約枠も Drop で確実に解放されていること
    assert_eq!(mgr1.status(MlModelId::Lama), MlModelStatus::NotInstalled);

    // 他プロセス相当の共有ロック保持中は cleanup_stale_staging が .tmp-* を消さない
    let models_dir = dir1.path().join("models");
    mgr1.ensure_models_dir().unwrap();
    let active_tmp = models_dir.join(".tmp-coreml-lama-1-otherproc-1");
    fs::create_dir_all(&active_tmp).unwrap();
    let held_shared = acquire_models_shared_lock_cancellable(
        &models_dir,
        &AtomicBool::new(false),
        MODELS_LOCK_MAX_WAIT,
        None,
    )
    .unwrap();
    assert_eq!(mgr1.cleanup_stale_staging(), 0);
    assert!(
        active_tmp.is_dir(),
        "他プロセス作業中の .tmp-* を消してはいけない"
    );
    drop(held_shared);

    // ロック解放後は掃除される
    assert_eq!(mgr1.cleanup_stale_staging(), 1);
    assert!(!active_tmp.exists());
}

/// `acquire_inference_lease` のディスク検証中も他モデルの `cancel()` がブロックされないこと（Gemini H3）。
#[test]
fn acquire_inference_lease_validation_does_not_block_other_model_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let release_guard = ReleaseGuard::new(release_tx);
    let entered_slot = Mutex::new(Some(entered_tx));
    let release_slot = Mutex::new(release_rx);

    let mut mgr_inner = MlModelManager::new(
        dir.path().join("models"),
        Arc::new(NoopModelDownloader),
        Arc::new(FakeCompiler::ok()),
    );
    mgr_inner.verify_hook = Some(Arc::new(move || {
        if let Some(tx) = entered_slot.lock().unwrap().take() {
            let _ = tx.send(());
        }
        let _ = release_slot.lock().unwrap().recv_timeout(TEST_SYNC_TIMEOUT);
    }));
    let mgr = Arc::new(mgr_inner);
    install_fake_ready(&mgr, MlModelId::Lama);

    // 別モデル（Sam2）の予約を張っておく
    let _sam_resv = mgr.reserve_download(MlModelId::Sam2).unwrap();

    let mgr_bg = Arc::clone(&mgr);
    let t = std::thread::spawn(move || mgr_bg.acquire_inference_lease(MlModelId::Lama));

    // Lama の acquire_inference_lease がロック外ディスク検証に入った状態で待つ
    entered_rx
        .recv_timeout(TEST_SYNC_TIMEOUT)
        .expect("worker did not reach verify_hook in time");
    // ManagerState ロックは解放済みなので Sam2 の cancel()・status() は即座に返る（デッドロックしない）
    assert!(mgr.cancel(MlModelId::Sam2));
    // 一方、Lama 自身の仮リースは保持中のため削除は Busy で拒否される
    assert!(matches!(
        mgr.delete(MlModelId::Lama),
        Err(ModelError::Busy(_))
    ));

    release_guard.release();
    let lease = t.join().unwrap().unwrap();
    drop(lease);
    // リース解放後は削除できる
    mgr.delete(MlModelId::Lama).unwrap();
}

/// `delete()` が壊れた（リンク先不在の）シンボリックリンクを見逃さず拒否すること（Gemini M4）。
#[test]
fn delete_rejects_broken_symlink_models_root() {
    let dir = tempfile::tempdir().unwrap();
    let dangling = dir.path().join("dangling_models");
    std::os::unix::fs::symlink(dir.path().join("nonexistent_target"), &dangling).unwrap();
    assert!(!dangling.exists());
    assert!(fs::symlink_metadata(&dangling).is_ok());

    let mgr = MlModelManager::new(
        dangling,
        Arc::new(NoopModelDownloader),
        Arc::new(NoopModelCompiler),
    );
    assert!(matches!(
        mgr.delete(MlModelId::Lama),
        Err(ModelError::Invalid(_))
    ));
}

/// `verify_installed_deep` が `PrecompiledMlModelC` の改ざんを検出し、
/// `read_and_validate_receipt` が非 16 進 64 文字ダイジェストを拒否すること（Gemini M10）。
#[test]
fn deep_verify_catches_precompiled_tampering_and_non_hex_digest() {
    let (pre_m, cm_bytes, mil_bytes, w_bytes) = make_tiny_precompiled_manifest();
    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("models");
    let mut dl = FakeDownloader::default();
    dl.payloads
        .insert(pre_m.files[0].url.to_string(), cm_bytes.clone());
    dl.payloads
        .insert(pre_m.files[1].url.to_string(), mil_bytes.clone());
    dl.payloads
        .insert(pre_m.files[2].url.to_string(), w_bytes.clone());
    let mgr = MlModelManager::new(
        models_dir.clone(),
        Arc::new(dl),
        Arc::new(NoopModelCompiler),
    );
    mgr.execute_download_manifest_body(&pre_m, 1, &AtomicBool::new(false), &mut |_| {})
        .unwrap();
    let target = mgr.install_target_dir(&pre_m);
    assert!(read_and_validate_receipt(&models_dir, &target, &pre_m).is_ok());

    // 1. 非 16 進 64 文字の compiled_artifacts[0].sha256 は領収書検証で拒否される
    let receipt_path = target.join(RECEIPT_FILE);
    let orig_receipt_raw = fs::read(&receipt_path).unwrap();
    let mut forged: InstalledReceipt = serde_json::from_slice(&orig_receipt_raw).unwrap();
    forged.compiled_artifacts[0].sha256 = "z".repeat(64);
    fs::write(&receipt_path, serde_json::to_vec(&forged).unwrap()).unwrap();
    assert!(read_and_validate_receipt(&models_dir, &target, &pre_m).is_err());

    // 2. 元領収書に戻した上で、同長バイト改ざん＋領収書ハッシュまで偽装しても
    //    マニフェスト固定 SHA-256 照合で改ざんを検出する
    let mut tampered_w = w_bytes.clone();
    tampered_w[0] ^= 0xff;
    fs::write(target.join("pre.mlmodelc/weights/weight.bin"), &tampered_w).unwrap();
    let new_tree_hash =
        hash_directory_tree_cancellable(&target.join("pre.mlmodelc"), None).unwrap();
    let mut forged2: InstalledReceipt = serde_json::from_slice(&orig_receipt_raw).unwrap();
    forged2.compiled_artifacts[0].sha256 = new_tree_hash;
    fs::write(&receipt_path, serde_json::to_vec(&forged2).unwrap()).unwrap();
    // サイズは同じなので軽量 receipt チェックは通るが、verify_installed_deep のマニフェスト個別 SHA-256 照合で確実に失敗する
    assert!(read_and_validate_receipt(&models_dir, &target, &pre_m).is_ok());
    assert!(matches!(
        mgr.verify_installed_deep_manifest(&pre_m),
        Err(ModelError::Corrupt(_))
    ));
}

#[test]
fn rejects_symlink_models_root_and_path_traversal() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real_models");
    fs::create_dir_all(&real).unwrap();
    let link = dir.path().join("link_models");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    let mgr = MlModelManager::new(
        link,
        Arc::new(NoopModelDownloader),
        Arc::new(NoopModelCompiler),
    );
    assert!(matches!(
        mgr.status(MlModelId::Lama),
        MlModelStatus::Corrupt { .. }
    ));
    assert!(matches!(
        mgr.delete(MlModelId::Lama),
        Err(ModelError::Invalid(_))
    ));

    assert!(safe_join_rel(dir.path(), "../escape").is_err());
    assert!(safe_join_rel(dir.path(), "/abs/path").is_err());
    assert!(safe_join_rel(dir.path(), "a\\b").is_err());
    assert!(safe_join_rel(dir.path(), "a\0b").is_err());
    assert!(safe_join_rel(dir.path(), "").is_err());
    assert!(safe_join_rel(dir.path(), "LaMa512.mlpackage/Manifest.json").is_ok());
}

#[test]
fn full_download_and_verified_local_import_flow_works_for_both_formats() {
    let (tiny_pkg_manifest, manifest_bytes, weight_bytes) = make_tiny_pkg_manifest();
    let (pre_manifest, cm_bytes, mil_bytes, w_bytes) = make_tiny_precompiled_manifest();

    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("models");

    // 1. MlPackageCompile ダウンロード E2E
    let mut dl = FakeDownloader::default();
    dl.payloads.insert(
        tiny_pkg_manifest.files[0].url.to_string(),
        manifest_bytes.clone(),
    );
    dl.payloads.insert(
        tiny_pkg_manifest.files[1].url.to_string(),
        weight_bytes.clone(),
    );
    let mgr = MlModelManager::new(
        models_dir.clone(),
        Arc::new(dl),
        Arc::new(FakeCompiler::ok()),
    );
    let mut phases = Vec::new();
    let receipt = mgr
        .execute_download_manifest_body(&tiny_pkg_manifest, 1, &AtomicBool::new(false), &mut |ev| {
            phases.push(ev.phase)
        })
        .unwrap();
    assert_eq!(receipt.source, InstallSource::Download);
    assert!(phases.contains(&ModelProgressPhase::Downloading));
    assert!(phases.contains(&ModelProgressPhase::Verifying));
    assert!(phases.contains(&ModelProgressPhase::Compiling));
    let target = mgr.install_target_dir(&tiny_pkg_manifest);
    assert!(target.join("Tiny.mlmodelc/coremldata.bin").is_file());
    assert!(!target.join("Tiny.mlpackage").exists());
    assert_eq!(non_lock_entries(&models_dir), vec![MlModelId::Lama.slug()]);
    assert!(read_and_validate_receipt(&models_dir, &target, &tiny_pkg_manifest).is_ok());

    // 2. `.mlpackage` 厳密 SHA-256 ローカル読込（シンボリックリンク拒否含む）
    let local_src = tempfile::tempdir().unwrap();
    fs::create_dir_all(
        local_src
            .path()
            .join("Tiny.mlpackage/Data/com.apple.CoreML/weights"),
    )
    .unwrap();
    fs::write(
        local_src.path().join("Tiny.mlpackage/Manifest.json"),
        &manifest_bytes,
    )
    .unwrap();
    fs::write(
        local_src
            .path()
            .join("Tiny.mlpackage/Data/com.apple.CoreML/weights/weight.bin"),
        &weight_bytes,
    )
    .unwrap();
    let mut import_phases = Vec::new();
    let local_rec = mgr
        .import_local_manifest(
            &tiny_pkg_manifest,
            &local_src.path().join("Tiny.mlpackage"),
            |ev| import_phases.push(ev.phase),
        )
        .unwrap();
    assert_eq!(local_rec.source, InstallSource::LocalImport);
    assert!(import_phases.contains(&ModelProgressPhase::Verifying));
    assert!(import_phases.contains(&ModelProgressPhase::Compiling));
    assert_eq!(import_phases.last(), Some(&ModelProgressPhase::Completed));
    assert!(read_and_validate_receipt(&models_dir, &target, &tiny_pkg_manifest).is_ok());

    // シンボリックリンクにすり替えたファイルは拒否される
    fs::remove_file(local_src.path().join("Tiny.mlpackage/Manifest.json")).unwrap();
    let outside = local_src.path().join("outside.json");
    fs::write(&outside, &manifest_bytes).unwrap();
    std::os::unix::fs::symlink(
        &outside,
        local_src.path().join("Tiny.mlpackage/Manifest.json"),
    )
    .unwrap();
    let sym_err = mgr
        .import_local_manifest(
            &tiny_pkg_manifest,
            &local_src.path().join("Tiny.mlpackage"),
            |_| {},
        )
        .unwrap_err();
    assert!(matches!(sym_err, ModelError::Invalid(_)), "{sym_err:?}");

    // 3. PrecompiledMlModelC ダウンロード＆ローカル読込（NoopModelCompiler でも成功）
    let mut pre_dl = FakeDownloader::default();
    pre_dl
        .payloads
        .insert(pre_manifest.files[0].url.to_string(), cm_bytes);
    pre_dl
        .payloads
        .insert(pre_manifest.files[1].url.to_string(), mil_bytes);
    pre_dl
        .payloads
        .insert(pre_manifest.files[2].url.to_string(), w_bytes);
    let pre_mgr = MlModelManager::new(
        models_dir.clone(),
        Arc::new(pre_dl),
        Arc::new(NoopModelCompiler),
    );
    let pre_rec = pre_mgr
        .execute_download_manifest_body(&pre_manifest, 2, &AtomicBool::new(false), &mut |_| {})
        .unwrap();
    assert_eq!(pre_rec.source, InstallSource::Download);
    let pre_target = pre_mgr.install_target_dir(&pre_manifest);
    assert!(read_and_validate_receipt(&models_dir, &pre_target, &pre_manifest).is_ok());

    // 4. コンパイル失敗時はロールバックされ残骸 0
    let dir_fail = tempfile::tempdir().unwrap();
    let models_fail = dir_fail.path().join("models");
    let mut dl_fail = FakeDownloader::default();
    dl_fail
        .payloads
        .insert(tiny_pkg_manifest.files[0].url.to_string(), manifest_bytes);
    dl_fail
        .payloads
        .insert(tiny_pkg_manifest.files[1].url.to_string(), weight_bytes);
    let mgr_fail = MlModelManager::new(
        models_fail.clone(),
        Arc::new(dl_fail),
        Arc::new(FakeCompiler {
            fail: true,
            cancel_during: None,
        }),
    );
    let err = mgr_fail
        .execute_download_manifest_body(&tiny_pkg_manifest, 3, &AtomicBool::new(false), &mut |_| {})
        .unwrap_err();
    assert!(matches!(err, ModelError::CompileFailed(_)), "{err:?}");
    assert!(non_lock_entries(&models_fail).is_empty());
}

#[test]
fn deep_verify_failure_persists_corrupt_status_until_reverified_or_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = Arc::new(MlModelManager::new(
        dir.path().join("models"),
        Arc::new(NoopModelDownloader),
        Arc::new(NoopModelCompiler),
    ));
    let receipt = install_fake_ready(&mgr, MlModelId::Lama);
    let m = manifest(MlModelId::Lama);
    assert!(matches!(
        mgr.status(MlModelId::Lama),
        MlModelStatus::Ready { .. }
    ));

    let weight = mgr
        .install_target_dir(m)
        .join(&receipt.compiled_artifacts[0].name)
        .join("weights/weight.bin");
    let original = fs::read(&weight).unwrap();
    fs::write(&weight, b"X").unwrap();

    let err = mgr.acquire_inference_lease(MlModelId::Lama).err().unwrap();
    assert!(matches!(err, ModelError::Corrupt(_)), "{err:?}");
    assert!(
        matches!(mgr.status(MlModelId::Lama), MlModelStatus::Corrupt { .. }),
        "深部検証失敗後は status() が Corrupt を維持すること"
    );
    // 2 回目のリース取得も即 Corrupt
    assert!(matches!(
        mgr.acquire_inference_lease(MlModelId::Lama).err(),
        Some(ModelError::Corrupt(_))
    ));

    // 復元＋再検証成功で Ready に戻る
    fs::write(&weight, &original).unwrap();
    mgr.verify_installed_deep(MlModelId::Lama).unwrap();
    assert!(matches!(
        mgr.status(MlModelId::Lama),
        MlModelStatus::Ready { .. }
    ));

    // 再破損 → verify_installed_deep 失敗で Corrupt 記憶 → 予約破棄や失敗した再導入では解除されない
    fs::write(&weight, b"Z").unwrap();
    assert!(matches!(
        mgr.verify_installed_deep(MlModelId::Lama),
        Err(ModelError::Corrupt(_))
    ));
    assert!(matches!(
        mgr.status(MlModelId::Lama),
        MlModelStatus::Corrupt { .. }
    ));
    drop(mgr.reserve_download(MlModelId::Lama).unwrap());
    assert!(
        matches!(mgr.status(MlModelId::Lama), MlModelStatus::Corrupt { .. }),
        "ダウンロード予約破棄後に Corrupt が誤解除されないこと"
    );
    let _ = mgr.import_local(MlModelId::Lama, dir.path());
    assert!(
        matches!(mgr.status(MlModelId::Lama), MlModelStatus::Corrupt { .. }),
        "失敗したローカル再導入後に Corrupt が誤解除されないこと"
    );
    mgr.delete(MlModelId::Lama).unwrap();
    assert!(matches!(
        mgr.status(MlModelId::Lama),
        MlModelStatus::NotInstalled
    ));
}
