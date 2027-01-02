//! `EditorStorage` の 2-Tx クラッシュ安全 CAS＋台帳プロトコル・ロック順序・障害注入・
//! `Db::write` panic 生存・`SideEffectRecorder` 世代分離の契約テスト（ADR-305）。

use std::sync::Arc;

use crate::CoreError;
use crate::db::trace::{SideEffectEvent, SideEffectRecorder};
use crate::edit::ml_assets::NewMlAsset;
use crate::library::{IntegrityDepth, Library, check_integrity, ledger};

#[test]
fn ephemeral_blob_place_and_release_preserve_exact_2tx_crash_safe_protocol_and_lock_order() {
    let dir = tempfile::tempdir().unwrap();
    let lib = Arc::new(Library::create(&dir.path().join("L")).unwrap());
    let storage = lib.editor_storage();
    let payload = b"kura-ephemeral-test-payload-v1";
    let expected_hash = *blake3::hash(payload).as_bytes();

    // 1. 新規配置は ingest_exclusive 内で announce(Place) -> CAS 配置 -> register+clear_pending の厳密全順序を刻む
    storage.enable_side_effect_trace();
    let (digest, blob_id, created) = storage.place_ephemeral_bytes("png", payload).unwrap();
    let place_trace = storage.take_side_effect_trace();
    assert!(created);
    assert!(blob_id > 0);
    assert_eq!(digest.0, expected_hash);
    assert_eq!(
        place_trace,
        vec![
            SideEffectEvent::IngestExclusiveAcquire,
            SideEffectEvent::DbWriteBegin,
            SideEffectEvent::LedgerAnnouncePlace(expected_hash),
            SideEffectEvent::DbWriteCommit,
            SideEffectEvent::CasFilePlaced(expected_hash),
            SideEffectEvent::DbWriteBegin,
            SideEffectEvent::LedgerRegister(expected_hash),
            SideEffectEvent::LedgerClearPending,
            SideEffectEvent::DbWriteCommit,
            SideEffectEvent::IngestExclusiveRelease,
        ],
        "place_ephemeral_bytes は announce(Place) -> CAS配置 -> register+clear_pending の全順序を厳守すること"
    );
    assert!(storage.content_path(&digest.0, "png").is_file());
    assert!(storage.blob_exists(&digest.0).unwrap());

    // 2. 同一内容の再配置は書き込み Tx 0 回で再利用する
    storage.enable_side_effect_trace();
    let (digest2, blob_id2, created2) = storage.place_ephemeral_bytes("png", payload).unwrap();
    let reuse_trace = storage.take_side_effect_trace();
    assert!(!created2);
    assert_eq!(digest2, digest);
    assert_eq!(blob_id2, blob_id);
    assert_eq!(
        reuse_trace,
        vec![
            SideEffectEvent::IngestExclusiveAcquire,
            SideEffectEvent::IngestExclusiveRelease,
        ]
    );

    // 3. 解放は ingest_exclusive 内で announce(Delete) -> release -> remove_files -> clear_pending の全順序を刻む
    storage.enable_side_effect_trace();
    storage.release_ephemeral_blobs(&[digest]);
    let release_trace = storage.take_side_effect_trace();
    assert_eq!(
        release_trace,
        vec![
            SideEffectEvent::IngestExclusiveAcquire,
            SideEffectEvent::DbWriteBegin,
            SideEffectEvent::LedgerAnnounceDelete(expected_hash),
            SideEffectEvent::DbWriteCommit,
            SideEffectEvent::DbWriteBegin,
            SideEffectEvent::LedgerRelease(expected_hash),
            SideEffectEvent::DbWriteCommit,
            SideEffectEvent::CasFileRemoved(expected_hash),
            SideEffectEvent::DbWriteBegin,
            SideEffectEvent::LedgerClearPending,
            SideEffectEvent::DbWriteCommit,
            SideEffectEvent::IngestExclusiveRelease,
        ],
        "release_ephemeral_blobs は announce(Delete) -> release -> remove_files -> clear_pending の全順序を厳守すること"
    );
    assert!(!storage.content_path(&digest.0, "png").exists());
    assert!(!storage.blob_exists(&digest.0).unwrap());

    let report = check_integrity(lib.db(), lib.layout(), 0, IntegrityDepth::Startup).unwrap();
    assert_eq!(
        (
            report.missing_files,
            report.orphan_files,
            report.unreferenced_blobs
        ),
        (0, 0, 0)
    );
}

#[test]
fn ml_register_and_pin_preserve_complete_lock_order_through_final_commit_and_error_propagation() {
    let dir = tempfile::tempdir().unwrap();
    let lib = Arc::new(Library::create(&dir.path().join("L")).unwrap());
    let storage = lib.editor_storage();

    // 最小有効 Gray8 PNG バイト列を生成
    let px = kura_engine::value::Raster::filled(
        4,
        4,
        kura_engine::value::PixelFormat::Gray8,
        None,
        &[128],
    )
    .unwrap();
    let img = kura_engine::Value::Image(Arc::new(kura_engine::value::Image {
        px,
        meta: Default::default(),
    }));
    let png = kura_engine::codec::CodecSet::pinned()
        .encode_bytes(&img, "png", &serde_json::json!({}), &kura_engine::NoMonitor)
        .unwrap()
        .0;

    storage.enable_side_effect_trace();
    let hit = storage
        .register_ml_png(
            &png,
            &NewMlAsset {
                generator: "apple.vision.foreground_mask/1",
                params_json: "{}",
                input_digest: [1u8; 32],
                input_key: [2u8; 32],
                os_version: "macOS-test",
                compute_device: "cpu",
            },
        )
        .unwrap();
    let reg_trace = storage.take_side_effect_trace();

    // 完全列検証: IngestReadAcquire -> BlobPinAcquire -> Tx1(Begin..Commit) -> Tx2(Begin..Commit) -> IngestReadRelease
    // （途中の早期 IngestReadRelease や BlobPinRelease が起きていないことを完全一致で保証）
    assert_eq!(
        reg_trace,
        vec![
            SideEffectEvent::IngestReadAcquire,
            SideEffectEvent::BlobPinAcquire(hit.record.hash),
            SideEffectEvent::DbWriteBegin,
            SideEffectEvent::DbWriteCommit,
            SideEffectEvent::DbWriteBegin,
            SideEffectEvent::DbWriteCommit,
            SideEffectEvent::IngestReadRelease,
        ],
        "ML 登録は最終コミット完了後まで IngestRead を保持し、ピンを離さないこと"
    );
    assert!(lib.is_blob_pinned(&hit.record.hash));

    // 既存 ML ブロブのピン取得も ingest_guard 保持中に行われること
    storage.enable_side_effect_trace();
    let pinned_map = storage.pin_existing_ml_blobs(&[hit.record.hash]).unwrap();
    let pin_trace = storage.take_side_effect_trace();
    assert!(pinned_map.contains_key(&hit.record.hash));
    assert_eq!(
        pin_trace,
        vec![
            SideEffectEvent::IngestReadAcquire,
            SideEffectEvent::BlobPinAcquire(hit.record.hash),
            SideEffectEvent::IngestReadRelease,
        ]
    );

    // 両方のピンを外したあとに sweep_unreferenced_ml が完全回収できること
    drop(pinned_map);
    drop(hit.pin);
    assert!(storage.sweep_unreferenced_ml().unwrap().removed_rows >= 1);
    let report = check_integrity(lib.db(), lib.layout(), 0, IntegrityDepth::Startup).unwrap();
    assert_eq!(
        (
            report.missing_files,
            report.orphan_files,
            report.unreferenced_blobs
        ),
        (0, 0, 0)
    );

    // DB クローズ後は pin_existing_ml_blobs が空マップへ黙殺せず Err(DbClosed) を伝播すること
    lib.close();
    assert!(matches!(
        storage.pin_existing_ml_blobs(&[hit.record.hash]),
        Err(CoreError::DbClosed)
    ));
}

#[test]
fn place_ephemeral_bytes_fault_injection_keeps_pending_when_cleanup_blocked_and_settles_later() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let lib = Arc::new(Library::create(&dir.path().join("L")).unwrap());
    let storage = lib.editor_storage();
    let payload = b"fault-injected-ephemeral-payload";
    let hash = *blake3::hash(payload).as_bytes();
    let final_path = lib.layout().content_path(&hash, "png");
    let bucket_dir = final_path.parent().unwrap().to_path_buf();
    let staging_dir = lib.layout().staging_dir();

    // 1. final_path に未登録ファイルを残した状態で bucket_dir と staging_dir を書込禁止（0o500）にし、
    //    stage_and_place と失敗後始末の remove_file(&final_path) の双方を本番経路で失敗させる。
    //    このとき clear_pending を呼ばず pending_blobs 行を保持して次回 settle_pending へ委ねること。
    std::fs::create_dir_all(&bucket_dir).unwrap();
    std::fs::write(&final_path, payload).unwrap();
    std::fs::create_dir_all(&staging_dir).unwrap();
    std::fs::set_permissions(&bucket_dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    std::fs::set_permissions(&staging_dir, std::fs::Permissions::from_mode(0o500)).unwrap();

    storage.enable_side_effect_trace();
    let res = storage.place_ephemeral_bytes("png", payload);
    let fault_trace = storage.take_side_effect_trace();

    std::fs::set_permissions(&staging_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&bucket_dir, std::fs::Permissions::from_mode(0o700)).unwrap();

    assert!(matches!(res, Err(CoreError::Io(_))), "unexpected: {res:?}");
    assert_eq!(
        fault_trace,
        vec![
            SideEffectEvent::IngestExclusiveAcquire,
            SideEffectEvent::DbWriteBegin,
            SideEffectEvent::LedgerAnnouncePlace(hash),
            SideEffectEvent::DbWriteCommit,
            SideEffectEvent::IngestExclusiveRelease,
        ],
        "ファイル削除不能な配置失敗時は clear_pending を呼ばず pending 行を保持すること"
    );
    let pending_cnt: i64 = lib
        .db()
        .read(|c| Ok(c.query_row("SELECT COUNT(*) FROM ledger_pending", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(pending_cnt, 1);

    // 2. 権限回復後の settle_pending が残置ファイルと pending 行を確実に片付ける
    assert_eq!(ledger::settle_pending(lib.db(), lib.layout()).unwrap(), 1);
    assert!(!final_path.exists());
    let report = check_integrity(lib.db(), lib.layout(), 0, IntegrityDepth::Startup).unwrap();
    assert_eq!(
        (
            report.missing_files,
            report.orphan_files,
            report.unreferenced_blobs
        ),
        (0, 0, 0)
    );
}

#[test]
fn db_write_panic_records_rollback_and_keeps_writer_alive_and_trace_isolates_generations() {
    let dir = tempfile::tempdir().unwrap();
    let lib = Arc::new(Library::create(&dir.path().join("L")).unwrap());
    let storage = lib.editor_storage();

    // 1. Db::write クロージャが INSERT 後に panic しても、ロールバック・トレース記録・スレッド生存を保つ
    storage.enable_side_effect_trace();
    let panic_res: crate::Result<()> = lib.db().write(|tx| {
        tx.execute(
            "INSERT INTO settings (key, value) VALUES ('panic_key', '\"v\"')",
            [],
        )?;
        panic!("intentional writer panic");
    });
    let trace = storage.take_side_effect_trace();
    assert!(matches!(panic_res, Err(CoreError::Invalid(_))));
    assert_eq!(
        trace,
        vec![
            SideEffectEvent::DbWriteBegin,
            SideEffectEvent::DbWriteRollback,
        ]
    );
    let count_after_panic: i64 = lib
        .db()
        .read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM settings WHERE key = 'panic_key'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(count_after_panic, 0);

    // 後続の書き込みが正常に完了すること（ライタースレッドが生存）
    lib.db()
        .write(|tx| {
            tx.execute(
                "INSERT INTO settings (key, value) VALUES ('after_panic', '\"ok\"')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let after_ok: String = lib
        .db()
        .read(|c| {
            Ok(c.query_row(
                "SELECT value FROM settings WHERE key = 'after_panic'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(after_ok, "\"ok\"");

    // 2. SideEffectRecorder 世代分離: 旧区間で取得した世代トークンは disable_and_take -> enable 後の新区間へ混入しない
    let recorder = SideEffectRecorder::default();
    recorder.enable();
    let old_gen = recorder.active_generation().expect("active gen 1");
    recorder.record_for_generation(old_gen, SideEffectEvent::IngestReadAcquire);
    let first_interval = recorder.disable_and_take();
    assert_eq!(first_interval, vec![SideEffectEvent::IngestReadAcquire]);

    recorder.enable();
    // 旧スレッドが遅延到着して旧世代トークンで書き込んでも無視される
    recorder.record_for_generation(old_gen, SideEffectEvent::IngestReadRelease);
    recorder.record(SideEffectEvent::DbWriteBegin);
    let second_interval = recorder.disable_and_take();
    assert_eq!(second_interval, vec![SideEffectEvent::DbWriteBegin]);
}
