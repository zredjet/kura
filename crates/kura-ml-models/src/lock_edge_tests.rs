//! Core ML モデル管理のロック境界条件・TOCTOU・世代キャッシュ回帰テスト。

use std::fs;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use kura_fs_os::open_flags::is_flock_unsupported;

use super::fs_ops::{dir_tree_size, remove_path_no_follow, slug_needs_staging_cleanup};
use super::locks::{
    ModelMutationLock, model_lock_path, open_regular_lock_file_create,
    try_acquire_model_exclusive_lock, verify_lock_file_identity,
};
use super::manager::MlModelManager;
use super::manager_test_support::{FakeCompiler, install_fake_ready};
use super::manifest::{CompiledBundleSpec, MlModelId, ModelManifest, ModelPackageFormat, manifest};
use super::receipt::RECEIPT_FILE;
use super::transport::{ModelError, NoopModelCompiler, NoopModelDownloader};
use super::types::{CompiledArtifactReceipt, InstallSource, InstalledReceipt, MlModelStatus};

/// 7. `<slug>` が非ディレクトリ（通常ファイル・シンボリックリンク）かつ既存ロック不在のとき、
///    ロックファイルを作らずに即時 `ModelError::Corrupt`（`status()` は `Corrupt`）を返すこと（PR #60 項目 1）。
#[test]
fn non_dir_slug_without_lock_file_returns_corrupt_without_creating_lock() {
    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("models");
    let mgr = Arc::new(MlModelManager::new(
        models_dir.clone(),
        Arc::new(NoopModelDownloader),
        Arc::new(NoopModelCompiler),
    ));
    mgr.ensure_models_dir().unwrap();

    // 通常ファイルで置き換えた <slug>（ロックファイル未作成）
    let lama_slug = models_dir.join(MlModelId::Lama.slug());
    fs::write(&lama_slug, b"not-a-directory").unwrap();
    assert!(matches!(
        mgr.acquire_inference_lease_cancellable(MlModelId::Lama, None),
        Err(ModelError::Corrupt(_))
    ));
    assert!(matches!(
        mgr.verify_installed_deep(MlModelId::Lama),
        Err(ModelError::Corrupt(_))
    ));
    assert!(matches!(
        mgr.status(MlModelId::Lama),
        MlModelStatus::Corrupt { .. }
    ));
    assert!(
        !model_lock_path(&models_dir, MlModelId::Lama).exists(),
        "非ディレクトリ <slug> の破損検知でロックファイルを作成してはならない"
    );

    // シンボリックリンクで置き換えた <slug>（ロックファイル未作成）
    let decoy = dir.path().join("decoy_dir");
    fs::create_dir_all(&decoy).unwrap();
    let sam_slug = models_dir.join(MlModelId::Sam2.slug());
    std::os::unix::fs::symlink(&decoy, &sam_slug).unwrap();
    assert!(matches!(
        mgr.acquire_inference_lease_cancellable(MlModelId::Sam2, None),
        Err(ModelError::Corrupt(_))
    ));
    assert!(matches!(
        mgr.verify_installed_deep(MlModelId::Sam2),
        Err(ModelError::Corrupt(_))
    ));
    assert!(matches!(
        mgr.status(MlModelId::Sam2),
        MlModelStatus::Corrupt { .. }
    ));
    assert!(!model_lock_path(&models_dir, MlModelId::Sam2).exists());
}

/// 8. `kura_fs_os::open_flags::is_flock_unsupported` の基本契約（OS 別 errno 詳細テストは `kura-fs-os` 側に集約）。
#[test]
fn is_flock_unsupported_excludes_permission_denied_and_accepts_unsupported() {
    assert!(is_flock_unsupported(&std::io::Error::from(
        std::io::ErrorKind::Unsupported
    )));
    assert!(!is_flock_unsupported(&std::io::Error::from(
        std::io::ErrorKind::PermissionDenied
    )));
}

/// 9. 開放／`flock` 後の `(dev, ino)` および `models_dir` 再検証が差し替え TOCTOU を `Invalid` で拒否すること（PR #60 項目 4）。
#[test]
fn verify_lock_file_identity_rejects_swapped_lock_file_and_models_dir() {
    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("models");
    fs::create_dir_all(&models_dir).unwrap();
    let lock_path = model_lock_path(&models_dir, MlModelId::Lama);

    let file = open_regular_lock_file_create(&models_dir, &lock_path).unwrap();
    assert!(verify_lock_file_identity(&models_dir, &file, &lock_path).is_ok());

    // 1. lock_path を別 inode の通常ファイルへ差し替えた場合 -> Invalid
    fs::remove_file(&lock_path).unwrap();
    fs::write(&lock_path, b"swapped").unwrap();
    assert!(matches!(
        verify_lock_file_identity(&models_dir, &file, &lock_path),
        Err(ModelError::Invalid(_))
    ));

    // 2. lock_path をシンボリックリンクへ差し替えた場合 -> Invalid
    let decoy = dir.path().join("decoy.lock");
    fs::write(&decoy, b"decoy").unwrap();
    fs::remove_file(&lock_path).unwrap();
    std::os::unix::fs::symlink(&decoy, &lock_path).unwrap();
    assert!(matches!(
        verify_lock_file_identity(&models_dir, &file, &lock_path),
        Err(ModelError::Invalid(_))
    ));

    // 3. lock_path をディレクトリへ差し替えた場合 -> Invalid
    fs::remove_file(&lock_path).unwrap();
    fs::create_dir(&lock_path).unwrap();
    assert!(matches!(
        verify_lock_file_identity(&models_dir, &file, &lock_path),
        Err(ModelError::Invalid(_))
    ));

    // 4. models_dir がシンボリックリンクへ差し替わった場合 -> Invalid
    let sym_models = dir.path().join("sym_models");
    std::os::unix::fs::symlink(&models_dir, &sym_models).unwrap();
    assert!(matches!(
        verify_lock_file_identity(&sym_models, &file, &lock_path),
        Err(ModelError::Invalid(_))
    ));
}

/// 10. `cleanup_stale_staging` の Level 1 SH フォールバック（他モデル変更中でも未競合モデルの `.old-*` を復元しつつ
///     ルート `.tmp-*` には触れない）と、健全導入済みモデルへの不要な Level 2 EX 回避（PR #60 項目 5）。
#[test]
fn cleanup_stale_staging_restores_uncontested_model_via_level1_sh_fallback_and_skips_clean_models()
{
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

    // Lama: target -> .old-*（置換途中クラッシュ状態）＋ 内部 .tmp-*
    install_fake_ready(&mgr_a, MlModelId::Lama);
    let lama_m = manifest(MlModelId::Lama);
    let lama_slug = models_dir.join(MlModelId::Lama.slug());
    let lama_target = mgr_a.install_target_dir(lama_m);
    let lama_old = lama_slug.join(".old-4242-1");
    let lama_tmp = lama_slug.join(".tmp-4242-2");
    fs::rename(&lama_target, &lama_old).unwrap();
    fs::create_dir_all(&lama_tmp).unwrap();

    // Sam2: 健全な導入済みモデル（.tmp-* / .old-* なし・ロックファイル未作成）
    install_fake_ready(&mgr_a, MlModelId::Sam2);
    assert!(!model_lock_path(&models_dir, MlModelId::Sam2).exists());

    // ルートに BiRefNet 用の進行中 .tmp-* を置き、他プロセス相当が BiRefNet の変更ロック（Level 1 SH + Level 2 EX）を保持
    let biref_root_tmp = models_dir.join(".tmp-coreml-birefnet-1-active-1");
    fs::create_dir_all(&biref_root_tmp).unwrap();
    let biref_mutation_lock =
        ModelMutationLock::acquire(&models_dir, MlModelId::BiRefNet, &AtomicBool::new(false))
            .unwrap();

    // Level 1 EX は Busy だが Level 1 SH フォールバックにより:
    // - ルート .tmp-* は BiRefNet 作業中のため絶対に消さない
    // - 未競合 Lama の .old-* は復元され、内部 .tmp-* は掃除される
    // - 健全な Sam2 は事前 peek でスキップされ Level 2 EX ロック自体を取得しない（ロックファイル不作成＆推論リース非競合）
    let cleaned = mgr_b.cleanup_stale_staging();
    assert_eq!(cleaned, 1);
    assert!(
        biref_root_tmp.is_dir(),
        "Level 1 SH フォールバック中はルート .tmp-* を消してはいけない"
    );
    assert!(
        lama_target.is_dir() && !lama_old.exists() && !lama_tmp.exists(),
        "他モデル変更中でも未競合モデルの .old-* は復元されること"
    );
    assert!(matches!(
        mgr_b.status(MlModelId::Lama),
        MlModelStatus::Ready { .. }
    ));
    assert!(
        !model_lock_path(&models_dir, MlModelId::Sam2).exists(),
        "健全モデルに対して不要な Level 2 EX ロックを取らないこと"
    );

    // 健全モデルの推論リース取得中も cleanup_stale_staging と競合せず正常完了する
    let sam_lease = mgr_b.acquire_inference_lease(MlModelId::Sam2).unwrap();
    drop(biref_mutation_lock);
    assert_eq!(mgr_b.cleanup_stale_staging(), 1);
    assert!(!biref_root_tmp.exists());
    assert!(matches!(
        mgr_b.status(MlModelId::Sam2),
        MlModelStatus::Ready { .. }
    ));
    drop(sam_lease);
}

/// 11. `verified_generations` が一時 `Busy` で無意味に消去されず、`verify_installed_deep` の破損検知時は確実に無効化されること（PR #60 項目 5）。
#[test]
fn verified_generations_survives_busy_and_clears_on_deep_verify_corrupt() {
    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("models");
    let mgr = Arc::new(MlModelManager::new(
        models_dir.clone(),
        Arc::new(NoopModelDownloader),
        Arc::new(FakeCompiler::ok()),
    ));
    let receipt = install_fake_ready(&mgr, MlModelId::Lama);

    // 初回リースで verified_generations を温める
    let lease = mgr.acquire_inference_lease(MlModelId::Lama).unwrap();
    drop(lease);
    assert!(
        mgr.lock_state()
            .verified_generations
            .contains_key(&MlModelId::Lama)
    );

    // 別プロセス相当の Level 2 EX による一時 Busy で verified_generations を捨てない
    let held_excl = try_acquire_model_exclusive_lock(&models_dir, MlModelId::Lama).unwrap();
    assert!(matches!(
        mgr.acquire_inference_lease(MlModelId::Lama),
        Err(ModelError::Busy(_))
    ));
    assert!(
        mgr.lock_state()
            .verified_generations
            .contains_key(&MlModelId::Lama),
        "一時 Busy で verified_generations を破棄してはならない"
    );
    drop(held_excl);

    // 重み改ざん後の verify_installed_deep 失敗で verified_generations が確実に消去され、
    // 後続 acquire_inference_lease が古いキャッシュをすり抜けないこと
    let m = manifest(MlModelId::Lama);
    let weight = mgr
        .install_target_dir(m)
        .join(&receipt.compiled_artifacts[0].name)
        .join("weights/weight.bin");
    fs::write(&weight, b"X").unwrap();
    assert!(matches!(
        mgr.verify_installed_deep(MlModelId::Lama),
        Err(ModelError::Corrupt(_))
    ));
    assert!(
        !mgr.lock_state()
            .verified_generations
            .contains_key(&MlModelId::Lama)
    );
    assert!(matches!(
        mgr.acquire_inference_lease(MlModelId::Lama),
        Err(ModelError::Corrupt(_))
    ));
}

/// 12. `status()` が非作成 Level 2 共有ロックで保護され、別プロセスの置換途中ギャップで一過性 `Corrupt`/`NotInstalled` を返さないこと（PR #60 項目 6）。
#[test]
fn status_uses_non_creating_shared_lock_and_avoids_transient_corrupt_during_swap() {
    // 12a. 未作成 models_dir・未導入モデルで一切ディスク作成しない
    let empty_dir = tempfile::tempdir().unwrap();
    let missing_models = empty_dir.path().join("missing-models");
    let mgr_empty = MlModelManager::new(
        missing_models.clone(),
        Arc::new(NoopModelDownloader),
        Arc::new(NoopModelCompiler),
    );
    assert_eq!(
        mgr_empty.status(MlModelId::Lama),
        MlModelStatus::NotInstalled
    );
    assert!(!missing_models.exists());

    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("models");
    let mgr_a = MlModelManager::new(
        models_dir.clone(),
        Arc::new(NoopModelDownloader),
        Arc::new(FakeCompiler::ok()),
    );
    let mgr_b = MlModelManager::new(
        models_dir.clone(),
        Arc::new(NoopModelDownloader),
        Arc::new(FakeCompiler::ok()),
    );

    install_fake_ready(&mgr_a, MlModelId::Lama);
    assert_eq!(mgr_b.status(MlModelId::Sam2), MlModelStatus::NotInstalled);
    assert!(
        !model_lock_path(&models_dir, MlModelId::Sam2).exists(),
        "未導入モデルへの status() でロックファイルを作成してはならない"
    );

    // 12b. 別プロセスが Level 2 EX を保持して target -> .old-* へ移動した置換ギャップ中でも、
    //      mgr_b.status() は Corrupt/NotInstalled/Compiling を返さず専用 Busy 状態で安全に報告する
    let held_excl = try_acquire_model_exclusive_lock(&models_dir, MlModelId::Lama).unwrap();
    let m = manifest(MlModelId::Lama);
    let target = mgr_a.install_target_dir(m);
    let old = models_dir.join(MlModelId::Lama.slug()).join(".old-swap-1");
    fs::rename(&target, &old).unwrap();

    assert_eq!(
        mgr_b.status(MlModelId::Lama),
        MlModelStatus::Busy {
            reason: "別プロセスで処理中…".into()
        }
    );
    let resolve_err = mgr_b.resolve_installed(MlModelId::Lama).unwrap_err();
    assert!(
        matches!(&resolve_err, ModelError::Busy(msg) if msg.contains("別プロセスで処理中です") && !msg.contains("導入処理中")),
        "{resolve_err:?}"
    );

    // 置換完了後に Level 2 EX を解放すれば即 Ready に戻る
    fs::rename(&old, &target).unwrap();
    drop(held_excl);
    assert!(matches!(
        mgr_b.status(MlModelId::Lama),
        MlModelStatus::Ready { .. }
    ));
}

/// 13. `ModelError::Canceled` の表示文言が全操作（ダウンロード／ローカル読込／削除）に対し中立であること（PR #60 項目 7）。
#[test]
fn canceled_error_display_is_action_neutral() {
    assert_eq!(
        ModelError::Canceled.to_string(),
        "AI モデルの操作を中止しました"
    );
}

/// 14. 既存 Level 2 ロックファイルが読み取り専用（`0400`）でも `O_RDONLY` 優先オープンにより
///     `status()`・`verify_installed_deep()`・`acquire_inference_lease()` の共有ロックが成功すること（PR #60 Pass 2 Low #2）。
#[test]
fn read_only_model_lock_file_allows_shared_read_locks() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("models");
    let mgr = Arc::new(MlModelManager::new(
        models_dir.clone(),
        Arc::new(NoopModelDownloader),
        Arc::new(FakeCompiler::ok()),
    ));
    install_fake_ready(&mgr, MlModelId::Lama);

    let lock_path = model_lock_path(&models_dir, MlModelId::Lama);
    let init_lease = mgr.acquire_inference_lease(MlModelId::Lama).unwrap();
    drop(init_lease);
    assert!(lock_path.is_file());

    fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o400)).unwrap();

    let status = mgr.status(MlModelId::Lama);
    let deep = mgr.verify_installed_deep(MlModelId::Lama);
    let lease = mgr.acquire_inference_lease(MlModelId::Lama);

    // テスト終了時の片付けを確実にするため権限を戻す
    let _ = fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o600));

    assert!(matches!(status, MlModelStatus::Ready { .. }), "{status:?}");
    assert!(deep.is_ok(), "{deep:?}");
    assert!(lease.is_ok(), "{:?}", lease.err());
}

/// 15. 空の `<slug>` ディレクトリ（`target` 欠損かつ `.tmp-*`/`.old-*` ゼロ）に対して
///     `cleanup_stale_staging()` が不要な Level 2 排他ロック取得・ロックファイル作成を行わないこと（PR #60 Pass 2 Low #3）。
#[test]
fn cleanup_stale_staging_skips_empty_slug_dir_without_creating_model_lock() {
    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("models");
    let mgr = MlModelManager::new(
        models_dir.clone(),
        Arc::new(NoopModelDownloader),
        Arc::new(NoopModelCompiler),
    );
    mgr.ensure_models_dir().unwrap();

    let empty_slug = models_dir.join(MlModelId::Lama.slug());
    fs::create_dir_all(&empty_slug).unwrap();
    assert!(!slug_needs_staging_cleanup(&empty_slug));

    assert_eq!(mgr.cleanup_stale_staging(), 0);
    assert!(
        !model_lock_path(&models_dir, MlModelId::Lama).exists(),
        ".tmp-*/.old-* が無い空 <slug> に対して不要なモデル別ロックファイルを作成してはならない"
    );
}

/// 16. `verify_installed_deep_manifest_mon` が `Invalid`・`Io` エラー時も `verified_generations` を消去し、
///     `Canceled` 時は保持すること（PR #60 Pass 2 Low #4）。
#[test]
fn deep_verify_clears_verified_generations_on_invalid_and_io_but_keeps_on_canceled() {
    use std::os::unix::fs::PermissionsExt;

    struct AlwaysCanceledMonitor;
    impl kura_engine::Monitor for AlwaysCanceledMonitor {
        fn canceled(&self) -> bool {
            true
        }
        fn progress(&self, _done: u64, _total: u64) {}
    }

    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("models");
    let mgr = Arc::new(MlModelManager::new(
        models_dir.clone(),
        Arc::new(NoopModelDownloader),
        Arc::new(FakeCompiler::ok()),
    ));
    let receipt = install_fake_ready(&mgr, MlModelId::Lama);

    // 1. Canceled では verified_generations を保持する
    let lease = mgr.acquire_inference_lease(MlModelId::Lama).unwrap();
    drop(lease);
    assert!(
        mgr.lock_state()
            .verified_generations
            .contains_key(&MlModelId::Lama)
    );
    let canceled_err = mgr
        .verify_installed_deep_manifest_mon(manifest(MlModelId::Lama), Some(&AlwaysCanceledMonitor))
        .unwrap_err();
    assert!(matches!(canceled_err, ModelError::Canceled));
    assert!(
        mgr.lock_state()
            .verified_generations
            .contains_key(&MlModelId::Lama),
        "Canceled で verified_generations を破棄してはならない"
    );

    // 2. Invalid エラー時に verified_generations を確実に消去する
    const BAD_BUNDLE_NAME: &str = "bad\\bundle.mlmodelc";
    const INVALID_BUNDLES: &[CompiledBundleSpec] = &[CompiledBundleSpec {
        source_mlpackage: None,
        compiled_name: BAD_BUNDLE_NAME,
        compute_units: "cpu_and_gpu",
    }];
    let invalid_manifest = ModelManifest {
        id: MlModelId::Lama,
        display_name: "Invalid Test",
        summary: "",
        license: "MIT",
        license_notice: None,
        upstream_repo: "https://example.com",
        commit_sha: "0000000000000000000000000000000000000000",
        format: ModelPackageFormat::MlPackageCompile,
        estimated_disk_bytes: 1,
        files: &[],
        bundles: INVALID_BUNDLES,
    };
    let invalid_target = mgr.install_target_dir(&invalid_manifest);
    let invalid_bundle = invalid_target.join(BAD_BUNDLE_NAME);
    fs::create_dir_all(invalid_bundle.join("weights")).unwrap();
    fs::write(invalid_bundle.join("coremldata.bin"), b"c").unwrap();
    fs::write(invalid_bundle.join("model.mil"), b"m").unwrap();
    fs::write(invalid_bundle.join("weights/weight.bin"), b"w").unwrap();
    let invalid_size = dir_tree_size(&invalid_bundle).unwrap();
    let invalid_receipt = InstalledReceipt {
        model_id: MlModelId::Lama.id().to_string(),
        manifest_digest: invalid_manifest.manifest_digest(),
        installed_at: 1,
        size_bytes: invalid_size,
        source: InstallSource::LocalImport,
        compiled_artifacts: vec![CompiledArtifactReceipt {
            name: BAD_BUNDLE_NAME.to_string(),
            sha256: "0".repeat(64),
        }],
    };
    fs::write(
        invalid_target.join(RECEIPT_FILE),
        serde_json::to_vec(&invalid_receipt).unwrap(),
    )
    .unwrap();
    let invalid_err = mgr
        .verify_installed_deep_manifest_mon(&invalid_manifest, None)
        .unwrap_err();
    assert!(
        matches!(invalid_err, ModelError::Invalid(_)),
        "{invalid_err:?}"
    );
    assert!(
        !mgr.lock_state()
            .verified_generations
            .contains_key(&MlModelId::Lama),
        "Invalid エラー時に verified_generations を消去すること"
    );
    let _ = remove_path_no_follow(&invalid_target);

    // 3. Io エラー時（0000 権限で読取不可）にも verified_generations を消去する
    let lease2 = mgr.acquire_inference_lease(MlModelId::Lama).unwrap();
    drop(lease2);
    assert!(
        mgr.lock_state()
            .verified_generations
            .contains_key(&MlModelId::Lama)
    );
    let weight = mgr
        .install_target_dir(manifest(MlModelId::Lama))
        .join(&receipt.compiled_artifacts[0].name)
        .join("weights/weight.bin");
    fs::set_permissions(&weight, fs::Permissions::from_mode(0o000)).unwrap();
    let io_err = mgr
        .verify_installed_deep_manifest_mon(manifest(MlModelId::Lama), None)
        .unwrap_err();
    let _ = fs::set_permissions(&weight, fs::Permissions::from_mode(0o600));
    assert!(matches!(io_err, ModelError::Io(_)), "{io_err:?}");
    assert!(
        !mgr.lock_state()
            .verified_generations
            .contains_key(&MlModelId::Lama),
        "Io エラー時に verified_generations を消去すること"
    );
}

/// 15. `target` 欠落時の起動時掃除で `fs::rename` 失敗または一過性 I/O エラー（`0000` 権限等）が起きた場合、
///     有効な `.old-*` バックアップを絶対に削除せず、障害解消後に正常復元できること（Phase 3 tri-review 回帰）。
#[test]
fn cleanup_stale_staging_preserves_valid_and_io_errored_old_backups_when_restore_fails() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let models_dir = dir.path().join("models");
    let mgr = Arc::new(MlModelManager::new(
        models_dir.clone(),
        Arc::new(NoopModelDownloader),
        Arc::new(FakeCompiler::ok()),
    ));
    install_fake_ready(&mgr, MlModelId::Lama);

    let lama_m = manifest(MlModelId::Lama);
    let slug_dir = models_dir.join(MlModelId::Lama.slug());
    let target = mgr.install_target_dir(lama_m);
    let valid_old = slug_dir.join(".old-9001-2");
    let corrupt_old = slug_dir.join(".old-9001-1");
    fs::rename(&target, &valid_old).unwrap();
    fs::create_dir_all(&corrupt_old).unwrap();
    fs::write(corrupt_old.join(RECEIPT_FILE), b"{broken").unwrap();

    // Case A: installed.json が一過性に読めない（0o000 権限 → ReceiptError::Io）ときは valid_old を削除せず保持し、
    // 確定破損の corrupt_old だけは掃除する
    let receipt_path = valid_old.join(RECEIPT_FILE);
    fs::set_permissions(&receipt_path, fs::Permissions::from_mode(0o000)).unwrap();
    let cleaned_a = mgr.cleanup_stale_staging();
    fs::set_permissions(&receipt_path, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(
        valid_old.is_dir(),
        "一過性 I/O エラー時に唯一の有効バックアップ .old-* を削除してはならない"
    );
    assert!(
        !corrupt_old.exists(),
        "確定破損の .old-* は安全に掃除されること"
    );
    assert_eq!(cleaned_a, 1);

    // Case B: slug_dir が書込禁止（0o500）で fs::rename(valid_old, target) が失敗しても valid_old を削除しない
    fs::set_permissions(&slug_dir, fs::Permissions::from_mode(0o500)).unwrap();
    let cleaned_b = mgr.cleanup_stale_staging();
    fs::set_permissions(&slug_dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(cleaned_b, 0);
    assert!(
        valid_old.is_dir() && !target.exists(),
        "rename 失敗時に唯一の有効バックアップ .old-* を削除してはならない"
    );

    // Case C: 権限回復後の再実行で valid_old が target へ完全復元され Ready に戻る
    let cleaned_c = mgr.cleanup_stale_staging();
    assert_eq!(cleaned_c, 0);
    assert!(target.is_dir() && !valid_old.exists());
    assert!(matches!(
        mgr.status(MlModelId::Lama),
        MlModelStatus::Ready { .. }
    ));
}
