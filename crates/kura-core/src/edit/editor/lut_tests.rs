//! M33b：`.cube` 3D LUT の固定資源ライフサイクル・Undo/Redo 復元・下書き再開・書き出し・セキュリティ・レシピ拒否テスト。

use std::sync::Arc;
use std::time::Duration;

use kura_engine::NoMonitor;
use kura_engine::codec::CodecSet;
use kura_engine::session::{CommitMode, Edit};
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster, Value};
use rusqlite::params;
use serde_json::json;

use super::*;
use crate::CoreError;
use crate::edit::fixed_format_id;
use crate::edit::recipes::{self, EditorPick};
use crate::edit::save_tests::{assert_consistent, assert_done};
use crate::edit::services::fake::FakeEngineFactory;
use crate::edit::{ENGINE_WORK_DIR, EditHandler};
use crate::jobs::{EventSink, JobKind, JobManager};
use crate::library::{Library, ledger};

const WAIT: Duration = Duration::from_secs(60);

struct LutEnv {
    dir: tempfile::TempDir,
    lib: Arc<Library>,
    jobs: JobManager,
    engine: Arc<EngineServices>,
}

impl LutEnv {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let lib = Arc::new(Library::create(&dir.path().join("L")).unwrap());
        let engine = Arc::new(EngineServices::new(
            Arc::new(FakeEngineFactory::default()),
            lib.layout().staging_dir().join(ENGINE_WORK_DIR),
        ));
        let sink: EventSink = Arc::new(|_| {});
        let jobs = JobManager::new(
            lib.clone(),
            vec![(JobKind::Edit, Arc::new(EditHandler::new(engine.clone())))],
            sink,
        )
        .unwrap();
        jobs.start().unwrap();
        Self {
            dir,
            lib,
            jobs,
            engine,
        }
    }

    fn env(&self) -> EditorEnv<'_> {
        EditorEnv {
            library: &self.lib,
            jobs: &self.jobs,
            engine: &self.engine,
        }
    }

    fn add_rgb8_item(&self, w: u32, h: u32) -> i64 {
        let px = Raster::filled(w, h, PixelFormat::Rgb8, None, &[100, 140, 90]).unwrap();
        let img = Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        }));
        let bytes = CodecSet::pinned()
            .encode_bytes(&img, "png", &json!({}), &NoMonitor)
            .unwrap()
            .0;
        let hash = *blake3::hash(&bytes).as_bytes();
        let path = self.lib.layout().content_path(&hash, "png");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let size = bytes.len() as i64;
        self.lib
            .db()
            .write(move |tx| {
                ledger::register(tx, &hash, "png", size as u64, 1)?;
                tx.execute(
                    "INSERT INTO items (hash, ext, kind, mime, size_bytes, width, height, title, original_name, original_path,
                                        source_site, imported_at, updated_at, thumb_state, proxy_state, analysis_state)
                     VALUES (?1, 'png', 'image', 'image/png', ?2, ?3, ?4, '写真', '写真.png', '/src/写真.png', 'local', 1, 1,
                             'ready', 'not_needed', 'ready')",
                    params![&hash[..], size, i64::from(w), i64::from(h)],
                )?;
                Ok(tx.last_insert_rowid())
            })
            .unwrap()
    }

    fn open(&self, item_id: i64, from_draft: bool) -> Opened {
        open(
            &self.env(),
            &OpenRequest {
                item_id,
                viewport: Viewport::whole(),
                from_draft,
                flatten_layers: false,
            },
        )
        .unwrap()
    }

    fn write_cube(&self, name: &str, content: &str) -> std::path::PathBuf {
        let p = self.dir.path().join(name);
        std::fs::write(&p, content).unwrap();
        p
    }

    fn wait_done(&self, job: JobId) {
        assert!(self.jobs.wait_idle(WAIT));
        let rec = self.jobs.get(job).unwrap();
        assert_done(&rec);
    }
}

fn warm_cube_2() -> String {
    let mut s = String::from("TITLE \"Warm 2\"\nLUT_3D_SIZE 2\n");
    for b in 0..2 {
        for g in 0..2 {
            for r in 0..2 {
                let rv = (r as f32 * 0.9 + 0.1).min(1.0);
                let gv = g as f32 * 0.95;
                let bv = b as f32 * 0.8;
                s.push_str(&format!("{rv:.6} {gv:.6} {bv:.6}\n"));
            }
        }
    }
    s
}

#[test]
fn cube_never_classified_as_library_item_but_fixed_format_id_resolves() {
    assert_eq!(crate::import::classify("cube"), None);
    assert_eq!(crate::import::format_id("cube"), None);
    assert_eq!(fixed_format_id("cube"), Some("cube"));
    assert_eq!(fixed_format_id("CUBE"), Some("cube"));
    assert_eq!(fixed_format_id("png"), Some("png"));
}

#[test]
fn attach_undo_redo_draft_reopen_and_recipe_rejection() {
    let env = LutEnv::new();
    let item_id = env.add_rgb8_item(16, 16);
    let cube_text = warm_cube_2();
    let cube_path = env.write_cube("warm.cube", &cube_text);
    let cube_hash = *blake3::hash(cube_text.as_bytes()).as_bytes();

    let opened = env.open(item_id, false);
    let session = opened.session.clone();

    let out = attach_lut_3d(
        &env.env(),
        &session,
        &cube_path,
        Some("working"),
        &Viewport::whole(),
    )
    .unwrap();
    assert_eq!(out.created.len(), 1);
    assert!(out.status.can_undo);
    assert!(out.status.dirty);
    let lut_node = out.created[0];
    assert!(
        env.lib
            .db()
            .read(|c| ledger::blob_of(c, &cube_hash))
            .unwrap()
            .is_some()
    );

    // レシピ保存では adjust.lut_3d を保持できない
    let graph = head_graph(&env.env(), &session).unwrap();
    let runtime = env.engine.runtime().unwrap();
    let recipe_err = recipes::create_from_editor(
        env.lib.db(),
        runtime,
        "Bad LUT Recipe",
        "",
        EditorPick {
            graph: &graph,
            keep: &[lut_node],
            with_format: false,
            bindings: vec![],
            pre_steps: vec![],
        },
    )
    .unwrap_err();
    assert!(
        matches!(recipe_err, CoreError::Invalid(_)),
        "expected Invalid recipe error, got {recipe_err:?}"
    );

    // 1) 同一セッションで Undo → 下書き行削除 → Redo により raw_bytes から同一 BLAKE3 ブロブが復元される
    let undone = step(&env.env(), &session, vec![Step::Undo], &Viewport::whole()).unwrap();
    assert!(!undone.status.can_undo);
    env.lib
        .db()
        .write(|tx| {
            tx.execute("DELETE FROM edit_draft_blobs", [])?;
            tx.execute("DELETE FROM edit_drafts", [])?;
            Ok(())
        })
        .unwrap();

    let redone = step(&env.env(), &session, vec![Step::Redo], &Viewport::whole()).unwrap();
    assert!(redone.status.can_undo);
    let (blob_id, ext, _) = env
        .lib
        .db()
        .read(|c| ledger::blob_of(c, &cube_hash))
        .unwrap()
        .expect("re-registered cube blob");
    assert!(blob_id > 0);
    assert_eq!(ext, "cube");

    // 2) 閉じて下書きから再開すると、下書きが新しい基準頭として復元され ephemeral .cube 追跡も引き継がれる
    // （`open(from_draft: true)` では下書きの頭が rev 0 になるため `can_undo` は false）
    env.engine.close_editor();
    let reopened = env.open(item_id, true);
    let session2 = reopened.session.clone();
    assert!(!reopened.outcome.status.can_undo);
    let reopened_graph = head_graph(&env.env(), &session2).unwrap();
    let lut_node_2 = reopened_graph
        .nodes
        .iter()
        .find(|n| n.op == "adjust.lut_3d")
        .expect("draft reopen keeps adjust.lut_3d")
        .id;
    assert!(reopened_graph.inputs.iter().any(|s| matches!(
        s.role,
        kura_engine::doc::InputRole::Fixed { hash } if hash == kura_engine::Digest(cube_hash)
    )));
    {
        let ed = editor_of(&env.env(), &session2).unwrap();
        let g = ed.lock_state();
        assert!(
            g.as_ref()
                .unwrap()
                .ephemeral_fixed_blobs
                .contains_key(&kura_engine::Digest(cube_hash)),
            "draft reopen must track .cube blob as ephemeral"
        );
    }

    // 3) 再開セッションでノード削除 → Undo → 通常保存 → 完了まで通り、DB 台帳整合性も保たれる
    let mut removed_graph = reopened_graph;
    let lut_pos = removed_graph
        .nodes
        .iter()
        .position(|n| n.id == lut_node_2)
        .unwrap();
    let prev_port = removed_graph.nodes[lut_pos].inputs[0];
    removed_graph.nodes.remove(lut_pos);
    for out in &mut removed_graph.outputs {
        if out.from == (kura_engine::doc::PortRef::Node { id: lut_node_2 }) {
            out.from = prev_port;
        }
    }
    let after_remove = step(
        &env.env(),
        &session2,
        vec![Step::Commit {
            edit: Edit::Replace {
                graph: removed_graph,
            },
            mode: CommitMode::Step,
        }],
        &Viewport::whole(),
    )
    .unwrap();
    assert!(after_remove.status.can_undo);
    let after_undo = step(&env.env(), &session2, vec![Step::Undo], &Viewport::whole()).unwrap();
    assert!(!after_undo.status.can_undo);
    assert!(
        env.lib
            .db()
            .read(|c| ledger::blob_of(c, &cube_hash))
            .unwrap()
            .is_some()
    );

    let saved = save(&env.env(), &session2, SaveMode::Overwrite, None).unwrap();
    env.wait_done(saved.job);
    env.engine.close_editor();
    assert_consistent(&env.lib);
}

#[test]
fn attach_and_export_reject_security_violations_and_non_allowlisted_ops() {
    let env = LutEnv::new();
    let item_id = env.add_rgb8_item(12, 12);
    let opened = env.open(item_id, false);
    let session = opened.session.clone();

    let valid_cube = env.write_cube("valid.cube", &warm_cube_2());
    #[cfg(unix)]
    {
        let link_in = env.dir.path().join("link.cube");
        std::os::unix::fs::symlink(&valid_cube, &link_in).unwrap();
        let err =
            attach_lut_3d(&env.env(), &session, &link_in, None, &Viewport::whole()).unwrap_err();
        assert!(matches!(err, EditorError::Invalid { .. }), "{err:?}");
    }

    // 不正 .cube（1D LUT）
    let lut1d = env.write_cube("bad1d.cube", "LUT_1D_SIZE 2\n0 0 0\n1 1 1\n");
    assert!(attach_lut_3d(&env.env(), &session, &lut1d, None, &Viewport::whole()).is_err());

    // 許可操作（adjust.exposure）のみなら書き出し可
    step(
        &env.env(),
        &session,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 0,
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 0.5 }),
                seed: Some(1),
                extra_inputs: vec![],
            },
            mode: CommitMode::Step,
        }],
        &Viewport::whole(),
    )
    .unwrap();
    let check_ok = check_lut_exportable(&env.env(), &session).unwrap();
    assert!(check_ok.exportable);
    assert!(check_ok.blocking_ops.is_empty());

    // ライブラリ内部・シンボリックリンク先・不正サイズを拒否
    let inside = env.lib.layout().root().join("escape.cube");
    assert!(export_lut_cube(&env.env(), &session, &inside, 17, Some("X")).is_err());
    assert!(
        export_lut_cube(
            &env.env(),
            &session,
            &env.dir.path().join("bad.cube"),
            32,
            None
        )
        .is_err()
    );
    #[cfg(unix)]
    {
        let target = env.dir.path().join("real.cube");
        std::fs::write(&target, "orig").unwrap();
        let link_out = env.dir.path().join("out-link.cube");
        std::os::unix::fs::symlink(&target, &link_out).unwrap();
        assert!(export_lut_cube(&env.env(), &session, &link_out, 17, None).is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "orig");
    }

    // 正常書き出し（17）
    let export_dest = env.dir.path().join("exported.cube");
    let res = export_lut_cube(&env.env(), &session, &export_dest, 17, Some("Test Export")).unwrap();
    assert_eq!(res.size, 17);
    assert!(res.size_bytes > 0);
    let body = std::fs::read_to_string(&export_dest).unwrap();
    assert!(body.contains("LUT_3D_SIZE 17\n"));
    assert!(body.contains("TITLE \"Test Export\"\n"));

    // 非許可操作（filter.gaussian_blur）が有効なら書き出しブロック
    step(
        &env.env(),
        &session,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 1,
                op: "filter.gaussian_blur".into(),
                v: 1,
                params: json!({ "radius": 2.0 }),
                seed: Some(2),
                extra_inputs: vec![],
            },
            mode: CommitMode::Step,
        }],
        &Viewport::whole(),
    )
    .unwrap();
    let check_blocked = check_lut_exportable(&env.env(), &session).unwrap();
    assert!(!check_blocked.exportable);
    assert_eq!(
        check_blocked.blocking_ops,
        vec!["filter.gaussian_blur".to_string()]
    );
    assert!(export_lut_cube(&env.env(), &session, &export_dest, 17, None).is_err());

    env.engine.close_editor();
}
