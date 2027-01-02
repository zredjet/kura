//! `batch_plan`（一括加工）の実 DB・本番投入配線・原子ロールバック・ピン所有権・ロック順・一過性譲り統合テスト（ADR-305）。

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kura_edit_contract::ActiveEditor;
use kura_engine::doc::NodeId;
use rusqlite::params;
use serde_json::json;

use super::batch::{
    BatchHandler, BatchMode, BatchRequest, MergeRequest, RecipeSource, start_batch, start_merge,
    start_undo,
};
use super::ml_assets::{self, NewMlAsset};
use super::recipes::{self, EditorPick};
use super::save_tests::{WAIT, add_item, assert_consistent, doc, flip, sprite};
use super::services::fake::FakeEngineFactory;
use super::{ENGINE_WORK_DIR, EngineServices};
use crate::CoreError;
use crate::db::trace::SideEffectEvent;
use crate::jobs::{JobContext, JobEnd, JobHandler, JobKind, JobManager, JobState};
use crate::library::{IntegrityDepth, Library, check_integrity};

#[derive(Debug)]
struct DummyActiveEditor {
    id: String,
    item_id: i64,
}

impl ActiveEditor for DummyActiveEditor {
    fn id(&self) -> &str {
        &self.id
    }
    fn item_id(&self) -> i64 {
        self.item_id
    }
    fn is_opening(&self) -> bool {
        false
    }
    fn shutdown(&self) {}
    fn into_any_arc(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }
}

#[test]
fn production_open_item_wiring_atomic_rollback_reopen_and_undo_short_circuit() {
    let dir = tempfile::tempdir().unwrap();
    let lib = Arc::new(Library::create(&dir.path().join("L")).unwrap());
    let lib_path = lib.layout().root().to_path_buf();
    let engine = Arc::new(EngineServices::new(
        Arc::new(FakeEngineFactory::default()),
        lib.layout().staging_dir().join(ENGINE_WORK_DIR),
    ));
    let jobs = JobManager::new(
        lib.clone(),
        vec![(JobKind::Batch, Arc::new(BatchHandler::new(engine.clone())))],
        Arc::new(|_| {}),
    )
    .unwrap();

    let (id1, _) = add_item(&lib, &sprite(1), "png", "開いている絵");
    let (id2, _) = add_item(&lib, &sprite(2), "png", "別の絵");
    let g = doc(&[flip("horizontal")], None);
    let keep: Vec<NodeId> = g.nodes.iter().map(|n| n.id).collect();
    let recipe_id = recipes::create_from_editor(
        lib.db(),
        engine.runtime().unwrap(),
        "反転",
        "",
        EditorPick {
            graph: &g,
            keep: &keep,
            with_format: true,
            bindings: Vec::new(),
            pre_steps: Vec::new(),
        },
    )
    .unwrap();

    // 1) 実在アイテム 0 件の投入失敗は jobs / batch_items ともに原子ロールバックされる
    let err = start_batch(
        lib.db(),
        &jobs,
        &engine,
        &BatchRequest {
            source: RecipeSource::Recipe(recipe_id),
            items: vec![999_999],
            mode: BatchMode::Overwrite,
            include_drafts: false,
        },
    )
    .unwrap_err();
    assert!(matches!(err, CoreError::Invalid(_)));
    let job_cnt: i64 = lib
        .db()
        .read(|c| Ok(c.query_row("SELECT count(*) FROM jobs", [], |r| r.get(0))?))
        .unwrap();
    let row_cnt: i64 = lib
        .db()
        .read(|c| Ok(c.query_row("SELECT count(*) FROM batch_items", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!((job_cnt, row_cnt), (0, 0));

    // 2) エディタで id1 を開いた状態での投入: Overwrite/SaveAs は投入時点で Open スキップ、Merge (ADR-198) は Pending
    engine.install_editor(Arc::new(DummyActiveEditor {
        id: "ed-1".into(),
        item_id: id1,
    }));
    let ow_job = start_batch(
        lib.db(),
        &jobs,
        &engine,
        &BatchRequest {
            source: RecipeSource::Recipe(recipe_id),
            items: vec![id1, id2],
            mode: BatchMode::Overwrite,
            include_drafts: false,
        },
    )
    .unwrap();
    let sa_job = start_batch(
        lib.db(),
        &jobs,
        &engine,
        &BatchRequest {
            source: RecipeSource::Recipe(recipe_id),
            items: vec![id1],
            mode: BatchMode::SaveAs {
                name: "{名前} 写し".into(),
            },
            include_drafts: false,
        },
    )
    .unwrap();
    let mg_job = start_merge(
        &jobs,
        &MergeRequest {
            items: vec![id1, id2],
            name: "シート".into(),
            sheet: kura_engine::selection::SheetParams::default(),
        },
    )
    .unwrap();

    let states_of = |jid: i64| -> Vec<(i64, String, Option<String>)> {
        lib.db()
            .read(|c| {
                let mut st = c.prepare(
                    "SELECT item_id, state, code FROM batch_items WHERE job_id = ?1 ORDER BY ord",
                )?;
                let rs = st.query_map([jid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                Ok(rs.collect::<std::result::Result<_, _>>()?)
            })
            .unwrap()
    };
    assert_eq!(
        states_of(ow_job),
        vec![
            (id1, "skipped".into(), Some("Open".into())),
            (id2, "pending".into(), None),
        ]
    );
    assert_eq!(
        states_of(sa_job),
        vec![(id1, "skipped".into(), Some("Open".into()))]
    );
    assert_eq!(
        states_of(mg_job),
        vec![(id1, "pending".into(), None), (id2, "pending".into(), None)]
    );

    // 3) Undo 前提短絡: 壊れた input_json を持つ無関係バッチが存在しても、実行中ソースに対する start_undo は即時 Busy を返す
    lib.db()
        .write(|tx| {
            tx.execute(
                "INSERT INTO jobs (kind, state, input_json, created_at)
                 VALUES ('batch', 'done', '{malformed-json', 1)",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let undo_busy = start_undo(lib.db(), &jobs, &engine, ow_job).unwrap_err();
    assert!(matches!(undo_busy, CoreError::Busy(_)));
    lib.db()
        .write(|tx| {
            tx.execute("DELETE FROM jobs WHERE input_json = '{malformed-json'", [])?;
            Ok(())
        })
        .unwrap();

    // 4) 投入後に id2 を開いた場合、実行時 skip_rules_policy で Open スキップされる + Merge は ADR-198 に従い完走
    engine.install_editor(Arc::new(DummyActiveEditor {
        id: "ed-2".into(),
        item_id: id2,
    }));
    jobs.start().unwrap();
    assert!(jobs.wait_idle(WAIT));
    assert_eq!(
        states_of(ow_job),
        vec![
            (id1, "skipped".into(), Some("Open".into())),
            (id2, "skipped".into(), Some("Open".into())),
        ]
    );
    assert_eq!(
        states_of(mg_job)
            .into_iter()
            .map(|(_, s, _)| s)
            .collect::<Vec<_>>(),
        vec!["saved".to_string(), "saved".to_string()]
    );

    // 5) ライブラリを閉じて再オープンしてもロールバック済み失敗投入の残骸ゼロ・全整合性維持
    engine.take_editor(None);
    drop(jobs);
    drop(engine);
    drop(lib);
    let reopened = Library::open(&lib_path).unwrap();
    let total_jobs: i64 = reopened
        .db()
        .read(|c| Ok(c.query_row("SELECT count(*) FROM jobs", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(total_jobs, 3);
    assert_consistent(&reopened);
}

#[test]
fn merge_transient_yield_resumes_instead_of_pausing_permanently() {
    let dir = tempfile::tempdir().unwrap();
    let lib = Arc::new(Library::create(&dir.path().join("L")).unwrap());
    let engine = Arc::new(EngineServices::new(
        Arc::new(FakeEngineFactory::default()),
        lib.layout().staging_dir().join(ENGINE_WORK_DIR),
    ));

    // Edit ジョブは即座に完了し、should_yield() が一過性に true -> false へ戻る状況を再現
    struct InstantEdit;
    impl JobHandler for InstantEdit {
        fn run(&self, _ctx: &JobContext) -> crate::Result<JobEnd> {
            Ok(JobEnd::Done {
                result_json: "{}".into(),
                message: None,
            })
        }
    }

    let (tx_in_prepare, rx_in_prepare) = std::sync::mpsc::sync_channel::<()>(1);
    let (tx_resume_prepare, rx_resume_prepare) = std::sync::mpsc::sync_channel::<()>(1);
    let armed = Arc::new(AtomicBool::new(true));
    let armed_cl = Arc::clone(&armed);
    let rx_resume = Mutex::new(rx_resume_prepare);
    let mut handler = BatchHandler::new(engine.clone());
    handler.before_prepare = Some(Arc::new(move |_| {
        if armed_cl.swap(false, Ordering::SeqCst) {
            let _ = tx_in_prepare.send(());
            let _ = rx_resume.lock().unwrap().recv_timeout(WAIT);
        }
    }));

    let jobs = Arc::new(
        JobManager::new(
            lib.clone(),
            vec![
                (JobKind::Batch, Arc::new(handler)),
                (JobKind::Edit, Arc::new(InstantEdit)),
            ],
            Arc::new(|_| {}),
        )
        .unwrap(),
    );
    jobs.start().unwrap();

    let (id1, _) = add_item(&lib, &sprite(11), "png", "一");
    let (id2, _) = add_item(&lib, &sprite(12), "png", "二");
    let merge_job = start_merge(
        &jobs,
        &MergeRequest {
            items: vec![id1, id2],
            name: "シート".into(),
            sheet: kura_engine::selection::SheetParams::default(),
        },
    )
    .unwrap();

    // merge の 1 件目の準備中に短い Edit ジョブを投入・完了させ、監視スレッドの yielding ラッチと
    // should_yield()==false 復帰を重ねる
    rx_in_prepare.recv_timeout(WAIT).unwrap();
    let edit_job = jobs.enqueue(JobKind::Edit, "{}".into()).unwrap();
    std::thread::sleep(Duration::from_millis(80));
    let _ = tx_resume_prepare.send(());
    assert!(jobs.wait_idle(WAIT));
    assert_eq!(jobs.get(edit_job).unwrap().state, JobState::Done);
    assert_eq!(
        jobs.get(merge_job).unwrap().state,
        JobState::Done,
        "一過性の譲り後に Paused へ固定されず自動再開して Done で完走すること"
    );
    assert_consistent(&lib);
}

#[test]
fn batch_row_blob_pin_ownership_isolation_and_unidirectional_lock_order() {
    let dir = tempfile::tempdir().unwrap();
    let lib = Arc::new(Library::create(&dir.path().join("L")).unwrap());
    let make_png = |val: u8| {
        let px = kura_engine::value::Raster::filled(
            4,
            4,
            kura_engine::value::PixelFormat::Gray8,
            None,
            &[val],
        )
        .unwrap();
        let img = kura_engine::Value::Image(Arc::new(kura_engine::value::Image {
            px,
            meta: Default::default(),
        }));
        kura_engine::codec::CodecSet::pinned()
            .encode_bytes(&img, "png", &json!({}), &kura_engine::NoMonitor)
            .unwrap()
            .0
    };

    lib.enable_side_effect_trace();
    let hit_a = ml_assets::register_png(
        &lib,
        &make_png(100),
        &NewMlAsset {
            generator: "apple.vision.foreground_mask/1",
            params_json: "{}",
            input_digest: [11u8; 32],
            input_key: [12u8; 32],
            os_version: "test",
            compute_device: "cpu",
        },
    )
    .unwrap();
    let trace_a = lib.take_side_effect_trace();
    let ingest_acq = trace_a
        .iter()
        .position(|e| matches!(e, SideEffectEvent::IngestReadAcquire))
        .unwrap();
    let pin_pos = trace_a
        .iter()
        .position(|e| matches!(e, SideEffectEvent::BlobPinAcquire(h) if *h == hit_a.record.hash))
        .unwrap();
    let last_commit = trace_a
        .iter()
        .rposition(|e| matches!(e, SideEffectEvent::DbWriteCommit))
        .unwrap();
    let ingest_rel = trace_a
        .iter()
        .rposition(|e| matches!(e, SideEffectEvent::IngestReadRelease))
        .unwrap();
    assert!(ingest_acq < pin_pos && pin_pos < last_commit && last_commit < ingest_rel);

    let hit_b = ml_assets::register_png(
        &lib,
        &make_png(200),
        &NewMlAsset {
            generator: "apple.vision.foreground_mask/1",
            params_json: "{}",
            input_digest: [21u8; 32],
            input_key: [22u8; 32],
            os_version: "test",
            compute_device: "cpu",
        },
    )
    .unwrap();

    let (blob_a, blob_b) = (hit_a.record.blob_id, hit_b.record.blob_id);
    let job_id: i64 = lib
        .db()
        .write(move |tx| {
            tx.execute(
                "INSERT INTO jobs (kind, state, input_json, created_at)
                 VALUES ('batch', 'running', '{}', 1)",
                [],
            )?;
            let jid = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO edit_job_blobs (job_id, row_ord, blob_id) VALUES (?1, 0, ?2)",
                params![jid, blob_a],
            )?;
            tx.execute(
                "INSERT INTO edit_job_blobs (job_id, row_ord, blob_id) VALUES (?1, 1, ?2)",
                params![jid, blob_b],
            )?;
            tx.execute(
                "INSERT INTO edit_job_blobs (job_id, row_ord, blob_id) VALUES (?1, -1, ?2)",
                params![jid, blob_b],
            )?;
            Ok(jid)
        })
        .unwrap();

    super::batch::release_batch_row_blobs(&lib, job_id, 0, vec![hit_a.pin]);
    let remaining: Vec<(i64, i64)> = lib
        .db()
        .read(|c| {
            let mut stmt = c.prepare(
                "SELECT row_ord, blob_id FROM edit_job_blobs WHERE job_id = ?1 ORDER BY row_ord",
            )?;
            let rows = stmt.query_map([job_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
        .unwrap();
    assert_eq!(remaining, vec![(-1, blob_b), (1, blob_b)]);
    assert_eq!(ml_assets::sweep_unreferenced(&lib).unwrap().removed_rows, 1);

    super::batch::release_batch_row_blobs(&lib, job_id, 1, vec![hit_b.pin]);
    lib.db()
        .write(move |tx| {
            tx.execute(
                "DELETE FROM edit_job_blobs WHERE job_id = ?1 AND row_ord = -1",
                [job_id],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(ml_assets::sweep_unreferenced(&lib).unwrap().removed_rows, 1);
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
fn undo_conflict_during_trash_triggers_retry_then_skips_trashed() {
    let dir = tempfile::tempdir().unwrap();
    let lib = Arc::new(Library::create(&dir.path().join("L")).unwrap());
    let engine = Arc::new(EngineServices::new(
        Arc::new(FakeEngineFactory::default()),
        lib.layout().staging_dir().join(ENGINE_WORK_DIR),
    ));
    let arm_trash = Arc::new(AtomicBool::new(false));
    let arm_cl = Arc::clone(&arm_trash);
    let lib_cl = Arc::clone(&lib);
    let mut handler = BatchHandler::new(engine.clone());
    handler.before_prepare = Some(Arc::new(move |item_id| {
        if arm_cl.swap(false, Ordering::SeqCst) {
            lib_cl
                .db()
                .write(move |tx| crate::items::trash(tx, &[item_id], 999))
                .unwrap();
        }
    }));
    let jobs = JobManager::new(
        lib.clone(),
        vec![(JobKind::Batch, Arc::new(handler))],
        Arc::new(|_| {}),
    )
    .unwrap();
    jobs.start().unwrap();

    let (orig_id, _) = add_item(&lib, &sprite(1), "png", "元画像");
    let g = doc(&[flip("horizontal")], None);
    let keep: Vec<NodeId> = g.nodes.iter().map(|n| n.id).collect();
    let recipe_id = recipes::create_from_editor(
        lib.db(),
        engine.runtime().unwrap(),
        "反転",
        "",
        EditorPick {
            graph: &g,
            keep: &keep,
            with_format: true,
            bindings: Vec::new(),
            pre_steps: Vec::new(),
        },
    )
    .unwrap();

    let save_as_job = start_batch(
        lib.db(),
        &jobs,
        &engine,
        &BatchRequest {
            source: RecipeSource::Recipe(recipe_id),
            items: vec![orig_id],
            mode: BatchMode::SaveAs {
                name: "{名前} 写し".into(),
            },
            include_drafts: false,
        },
    )
    .unwrap();
    assert!(jobs.wait_idle(WAIT));
    assert_eq!(jobs.get(save_as_job).unwrap().state, JobState::Done);

    arm_trash.store(true, Ordering::SeqCst);
    let undo_job = start_undo(lib.db(), &jobs, &engine, save_as_job).unwrap();
    assert!(jobs.wait_idle(WAIT));
    assert_eq!(jobs.get(undo_job).unwrap().state, JobState::Done);

    let (state, code): (String, Option<String>) = lib
        .db()
        .read(|c| {
            Ok(c.query_row(
                "SELECT state, code FROM batch_items WHERE job_id = ?1 AND ord = 0",
                [undo_job],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .unwrap();
    assert_eq!(
        (state.as_str(), code.as_deref()),
        ("skipped", Some("Trashed"))
    );
    assert_consistent(&lib);
}
