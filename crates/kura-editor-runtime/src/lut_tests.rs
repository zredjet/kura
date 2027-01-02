//! M33b：`.cube` 3D LUT の固定資源ライフサイクル・Undo/Redo 復元・下書き再開・書き出し・セキュリティ・レシピ拒否テスト。

use std::sync::Arc;
use std::time::Duration;

use kura_engine::NoMonitor;
use kura_engine::codec::CodecSet;
use kura_engine::session::{CommitMode, Edit};
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster, Value};
use rusqlite::params;
use serde_json::json;

use super::lut::write_cube_atomic_at;
use super::*;
use kura_core::CoreError;
use kura_core::edit::fixed_format_id;
use kura_core::edit::recipes::{self, EditorPick};
use kura_core::edit::{ENGINE_WORK_DIR, EditHandler};
use kura_core::jobs::{EventSink, JobKind, JobManager};
use kura_core::library::{Library, ledger};
use kura_core_test_support::FakeEngineFactory;
use kura_core_test_support::{assert_consistent, assert_done};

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
            storage: self.lib.editor_storage(),
            jobs: &self.jobs,
            engine: &self.engine,
        }
    }

    fn add_rgb8_item(&self, w: u32, h: u32) -> i64 {
        self.add_rgb8_item_rgb(w, h, &[100, 140, 90])
    }

    fn add_rgb8_item_rgb(&self, w: u32, h: u32, rgb: &[u8; 3]) -> i64 {
        let px = Raster::filled(w, h, PixelFormat::Rgb8, None, rgb).unwrap();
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
    assert_eq!(kura_core::import::classify("cube"), None);
    assert_eq!(kura_core::import::format_id("cube"), None);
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
    // （`open(from_draft: true)` では下書きのヘッドが rev 0 になるため `can_undo` は false）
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

#[test]
fn h1_remove_node_prunes_unused_fixed_lut_and_preserves_shared_lut() {
    let env = LutEnv::new();
    let item_id = env.add_rgb8_item(16, 16);
    let cube_text = warm_cube_2();
    let cube_path = env.write_cube("remove.cube", &cube_text);
    let cube_hash = *blake3::hash(cube_text.as_bytes()).as_bytes();

    let opened = env.open(item_id, false);
    let session = opened.session.clone();

    let out1 = attach_lut_3d(
        &env.env(),
        &session,
        &cube_path,
        Some("working"),
        &Viewport::whole(),
    )
    .unwrap();
    let lut1 = out1.created[0];

    // 単一ノード削除で未使用 Fixed スロットとブロブが即座に回収される
    step(
        &env.env(),
        &session,
        vec![Step::Commit {
            edit: Edit::RemoveNode { node: lut1 },
            mode: CommitMode::Step,
        }],
        &Viewport::whole(),
    )
    .unwrap();
    let g_after_rm = head_graph(&env.env(), &session).unwrap();
    assert!(
        !g_after_rm
            .inputs
            .iter()
            .any(|s| matches!(s.role, kura_engine::doc::InputRole::Fixed { .. })),
        "unused Fixed slot leaked: {:?}",
        g_after_rm.inputs
    );
    assert!(
        env.lib
            .db()
            .read(|c| ledger::blob_of(c, &cube_hash))
            .unwrap()
            .is_none()
    );

    // Undo で adjust.lut_3d と .cube ブロブが raw_bytes から完全復元される
    step(&env.env(), &session, vec![Step::Undo], &Viewport::whole()).unwrap();
    assert!(
        env.lib
            .db()
            .read(|c| ledger::blob_of(c, &cube_hash))
            .unwrap()
            .is_some()
    );

    // 同じ LUT を 2 ノードで共有：1 つ消しても残存し、最後を消すと消える
    let out2 = attach_lut_3d(
        &env.env(),
        &session,
        &cube_path,
        Some("srgb"),
        &Viewport::whole(),
    )
    .unwrap();
    let lut2 = out2.created[0];
    step(
        &env.env(),
        &session,
        vec![Step::Commit {
            edit: Edit::RemoveNode { node: lut2 },
            mode: CommitMode::Step,
        }],
        &Viewport::whole(),
    )
    .unwrap();
    let g_shared = head_graph(&env.env(), &session).unwrap();
    assert!(
        g_shared.inputs.iter().any(|s| matches!(
            s.role,
            kura_engine::doc::InputRole::Fixed { hash } if hash == kura_engine::Digest(cube_hash)
        )),
        "shared Fixed slot must remain"
    );
    assert!(
        env.lib
            .db()
            .read(|c| ledger::blob_of(c, &cube_hash))
            .unwrap()
            .is_some()
    );

    step(
        &env.env(),
        &session,
        vec![Step::Commit {
            edit: Edit::RemoveNode { node: lut1 },
            mode: CommitMode::Step,
        }],
        &Viewport::whole(),
    )
    .unwrap();
    let g_empty = head_graph(&env.env(), &session).unwrap();
    assert!(
        !g_empty
            .inputs
            .iter()
            .any(|s| matches!(s.role, kura_engine::doc::InputRole::Fixed { .. }))
    );

    let saved = save(&env.env(), &session, SaveMode::Overwrite, None).unwrap();
    env.wait_done(saved.job);
    let version_inputs: i64 = env
        .lib
        .db()
        .read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM item_version_inputs WHERE role = 'fixed'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(version_inputs, 0);
    env.engine.close_editor();
    assert_consistent(&env.lib);
}

#[test]
fn h2_reused_cube_is_tracked_and_stale_lut_reaped_on_branch_replace() {
    let env = LutEnv::new();
    let item_a = env.add_rgb8_item_rgb(12, 12, &[100, 140, 90]);
    let item_b = env.add_rgb8_item_rgb(12, 12, &[80, 120, 160]);
    let cube_a_text = warm_cube_2();
    let cube_b_text = "TITLE \"Alt 2\"\nLUT_3D_SIZE 2\n\
0 0 0\n0.8 0 0\n0 0.8 0\n0.8 0.8 0\n0 0 0.8\n0.8 0 0.8\n0 0.8 0.8\n0.8 0.8 0.8\n";
    let path_a = env.write_cube("film_a.cube", &cube_a_text);
    let path_b = env.write_cube("film_b.cube", cube_b_text);
    let hash_a = *blake3::hash(cube_a_text.as_bytes()).as_bytes();
    let hash_b = *blake3::hash(cube_b_text.as_bytes()).as_bytes();

    // Item A に添付して閉じる（下書きに保持）
    let open_a = env.open(item_a, false);
    attach_lut_3d(
        &env.env(),
        &open_a.session,
        &path_a,
        Some("working"),
        &Viewport::whole(),
    )
    .unwrap();
    env.engine.close_editor();

    // Item B に同一 film_a.cube を添付（created_new_blob == false）→ 必ず ephemeral 追跡される
    let open_b = env.open(item_b, false);
    let sess_b = open_b.session.clone();
    attach_lut_3d(
        &env.env(),
        &sess_b,
        &path_a,
        Some("working"),
        &Viewport::whole(),
    )
    .unwrap();
    {
        let ed = editor_of(&env.env(), &sess_b).unwrap();
        let g = ed.lock_state();
        assert!(
            g.as_ref()
                .unwrap()
                .ephemeral_fixed_blobs
                .contains_key(&kura_engine::Digest(hash_a))
        );
    }

    // A の下書きを破棄 → B で Undo すると未参照 0、Redo で復元 → 再開 → 保存成功
    discard_draft(&env.env(), item_a).unwrap();
    step(&env.env(), &sess_b, vec![Step::Undo], &Viewport::whole()).unwrap();
    assert!(
        env.lib
            .db()
            .read(|c| ledger::blob_of(c, &hash_a))
            .unwrap()
            .is_none()
    );
    step(&env.env(), &sess_b, vec![Step::Redo], &Viewport::whole()).unwrap();
    assert!(
        env.lib
            .db()
            .read(|c| ledger::blob_of(c, &hash_a))
            .unwrap()
            .is_some()
    );
    env.engine.close_editor();
    let reopen_b = env.open(item_b, true);
    let saved = save(&env.env(), &reopen_b.session, SaveMode::Overwrite, None).unwrap();
    env.wait_done(saved.job);
    env.engine.close_editor();
    assert_consistent(&env.lib);

    // 未保存の LUT C → Undo → LUT B で Redo ブランチから外れた LUT C が fixed_pool / blobs から即座に解放される
    // （`hash_a` は上で Item B が保存済みのため DB 台帳に残存するのが正しい）
    let cube_c_text = "TITLE \"Fresh C\"\nLUT_3D_SIZE 2\n\
0 0 0\n0.7 0 0\n0 0.7 0\n0.7 0.7 0\n0 0 0.7\n0.7 0 0.7\n0 0.7 0.7\n0.7 0.7 0.7\n";
    let path_c = env.write_cube("film_c.cube", cube_c_text);
    let hash_c = *blake3::hash(cube_c_text.as_bytes()).as_bytes();
    let item_c = env.add_rgb8_item_rgb(12, 12, &[150, 90, 60]);
    let open_c = env.open(item_c, false);
    let sess_c = open_c.session.clone();
    attach_lut_3d(
        &env.env(),
        &sess_c,
        &path_c,
        Some("working"),
        &Viewport::whole(),
    )
    .unwrap();
    step(&env.env(), &sess_c, vec![Step::Undo], &Viewport::whole()).unwrap();
    attach_lut_3d(
        &env.env(),
        &sess_c,
        &path_b,
        Some("working"),
        &Viewport::whole(),
    )
    .unwrap();
    {
        let ed = editor_of(&env.env(), &sess_c).unwrap();
        let g = ed.lock_state();
        let st = g.as_ref().unwrap();
        assert!(
            !st.ephemeral_fixed_blobs
                .contains_key(&kura_engine::Digest(hash_c))
        );
        assert!(
            !st.fixed_pool
                .keys()
                .any(|(d, _)| *d == kura_engine::Digest(hash_c))
        );
        assert!(
            st.ephemeral_fixed_blobs
                .contains_key(&kura_engine::Digest(hash_b))
        );
    }
    assert!(
        env.lib
            .db()
            .read(|c| ledger::blob_of(c, &hash_c))
            .unwrap()
            .is_none()
    );
    assert!(
        env.lib
            .db()
            .read(|c| ledger::blob_of(c, &hash_a))
            .unwrap()
            .is_some()
    );
    env.engine.close_editor();
    assert_consistent(&env.lib);
}

#[test]
fn h6_masked_lut_supports_remove_node_mask() {
    let env = LutEnv::new();
    let item_id = env.add_rgb8_item(16, 16);
    let cube_path = env.write_cube("masked.cube", &warm_cube_2());
    let opened = env.open(item_id, false);
    let session = opened.session.clone();
    let attached = attach_lut_3d(
        &env.env(),
        &session,
        &cube_path,
        Some("working"),
        &Viewport::whole(),
    )
    .unwrap();
    let lut_id = attached.created[0];
    let mut g = head_graph(&env.env(), &session).unwrap();
    let prev = g.nodes.iter().find(|n| n.id == lut_id).unwrap().inputs[0];
    let mask_id = kura_engine::doc::NodeId(g.next_id);
    let blend_id = kura_engine::doc::NodeId(g.next_id + 1);
    g.next_id += 2;
    g.nodes.push(kura_engine::doc::Node {
        id: mask_id,
        op: "mask.shape".into(),
        v: 1,
        params: json!({ "kind": "rect", "rect": { "x": 0, "y": 0, "w": 16, "h": 16 } }),
        inputs: vec![prev],
        seed: 0,
        enabled: true,
        meta: None,
    });
    g.nodes.push(kura_engine::doc::Node {
        id: blend_id,
        op: "layer.blend".into(),
        v: 1,
        params: json!({ "mode": "normal", "opacity": 1.0 }),
        inputs: vec![
            prev,
            kura_engine::doc::PortRef::Node { id: lut_id },
            kura_engine::doc::PortRef::Node { id: mask_id },
        ],
        seed: 0,
        enabled: true,
        meta: None,
    });
    g.outputs[0].from = kura_engine::doc::PortRef::Node { id: blend_id };
    step(
        &env.env(),
        &session,
        vec![Step::Commit {
            edit: Edit::Replace { graph: g },
            mode: CommitMode::Step,
        }],
        &Viewport::whole(),
    )
    .unwrap();
    // RemoveNodeMask が adjust.lut_3d（2 入力：prev + Fixed Input）を拒否せずメインチェーンへ昇格させる
    let out = step(
        &env.env(),
        &session,
        vec![Step::RemoveNodeMask { node: blend_id }],
        &Viewport::whole(),
    )
    .unwrap();
    assert_eq!(out.created, vec![lut_id]);
    let after = head_graph(&env.env(), &session).unwrap();
    assert_eq!(
        after.outputs[0].from,
        kura_engine::doc::PortRef::Node { id: lut_id }
    );
    env.engine.close_editor();
}

#[test]
fn m2_export_defenses_hidden_layer_broken_link_tmp_collision_cancel_and_space_reset() {
    let env = LutEnv::new();
    let item_id = env.add_rgb8_item(16, 16);
    let opened = env.open(item_id, false);
    let session = opened.session.clone();

    // 非表示レイヤー＋有効露出なら書き出し可
    let mut g = head_graph(&env.env(), &session).unwrap();
    let exp_id = kura_engine::doc::NodeId(g.next_id);
    let blank_id = kura_engine::doc::NodeId(g.next_id + 1);
    let blend_id = kura_engine::doc::NodeId(g.next_id + 2);
    g.next_id += 3;
    g.nodes.push(kura_engine::doc::Node {
        id: exp_id,
        op: "adjust.exposure".into(),
        v: 1,
        params: json!({ "ev": 0.4 }),
        inputs: vec![g.outputs[0].from],
        seed: 0,
        enabled: true,
        meta: None,
    });
    g.nodes.push(kura_engine::doc::Node {
        id: blank_id,
        op: "image.blank".into(),
        v: 1,
        params: json!({ "width": 16, "height": 16, "format": "rgba8" }),
        inputs: vec![],
        seed: 0,
        enabled: true,
        meta: None,
    });
    g.nodes.push(kura_engine::doc::Node {
        id: blend_id,
        op: "layer.blend".into(),
        v: 1,
        params: json!({ "mode": "normal", "opacity": 100.0, "offset": { "x": 0, "y": 0 } }),
        inputs: vec![
            kura_engine::doc::PortRef::Node { id: exp_id },
            kura_engine::doc::PortRef::Node { id: blank_id },
        ],
        seed: 0,
        enabled: false,
        meta: None,
    });
    g.outputs[0].from = kura_engine::doc::PortRef::Node { id: blend_id };
    step(
        &env.env(),
        &session,
        vec![Step::Commit {
            edit: Edit::Replace { graph: g },
            mode: CommitMode::Step,
        }],
        &Viewport::whole(),
    )
    .unwrap();
    let chk = check_lut_exportable(&env.env(), &session).unwrap();
    assert!(chk.exportable);

    // 壊れたシンボリックリンク書き出し先を描画前に Invalid で拒否
    #[cfg(unix)]
    {
        let broken = env.dir.path().join("broken-link.cube");
        std::os::unix::fs::symlink(env.dir.path().join("does-not-exist.cube"), &broken).unwrap();
        let err = export_lut_cube(&env.env(), &session, &broken, 17, None).unwrap_err();
        assert!(matches!(err, EditorError::Invalid { .. }), "{err:?}");
    }

    // 一時ファイル衝突時は既存一時ファイルを消さずに別番号へ再試行して成功する
    let col_dir = env.dir.path().join("collision");
    std::fs::create_dir_all(&col_dir).unwrap();
    let col_dir_canon = col_dir.canonicalize().unwrap();
    let seq = std::sync::atomic::AtomicU64::new(100);
    let existing_tmp = col_dir_canon.join(format!(".kura-lut-{}-100.tmp", std::process::id()));
    std::fs::write(&existing_tmp, "keep-me").unwrap();
    let out_path = write_cube_atomic_at(
        &col_dir_canon,
        &std::ffi::OsString::from("ok.cube"),
        b"LUT_3D_SIZE 2\n",
        &NoMonitor,
        &seq,
    )
    .unwrap();
    assert_eq!(std::fs::read_to_string(&existing_tmp).unwrap(), "keep-me");
    assert_eq!(
        std::fs::read_to_string(&out_path).unwrap(),
        "LUT_3D_SIZE 2\n"
    );

    // キャンセル時は Canceled を返し一時ファイルを残さない
    let cancel = kura_engine::monitor::CancelFlag::default();
    cancel.cancel();
    let err = write_cube_atomic_at(
        &col_dir_canon,
        &std::ffi::OsString::from("canceled.cube"),
        b"nope",
        &cancel,
        &seq,
    )
    .unwrap_err();
    assert!(matches!(err, EditorError::Canceled), "{err:?}");
    assert!(!col_dir_canon.join("canceled.cube").exists());

    // graph_space_reset が未プールの adjust.lut_3d 固定入力へ Shape::Lut を割り当てる
    {
        let mut fake_g = kura_engine::Graph::new_single();
        fake_g.inputs.push(kura_engine::doc::InputSlot {
            id: kura_engine::doc::InputId(1),
            role: kura_engine::doc::InputRole::Fixed {
                hash: kura_engine::Digest([0x77; 32]),
            },
            decode: kura_engine::doc::DecodeOptions::default(),
        });
        fake_g.nodes.push(kura_engine::doc::Node {
            id: kura_engine::doc::NodeId(0),
            op: "adjust.lut_3d".into(),
            v: 1,
            params: json!({ "intensity": 100.0, "colorSpace": "working" }),
            inputs: vec![
                kura_engine::doc::PortRef::Input {
                    id: kura_engine::doc::InputId(0),
                },
                kura_engine::doc::PortRef::Input {
                    id: kura_engine::doc::InputId(1),
                },
            ],
            seed: 0,
            enabled: true,
            meta: None,
        });
        fake_g.next_id = 1;
        fake_g.outputs[0].from = kura_engine::doc::PortRef::Node {
            id: kura_engine::doc::NodeId(0),
        };
        let ed = editor_of(&env.env(), &session).unwrap();
        let g_st = ed.lock_state();
        let reset = save_ops::graph_space_reset(&ed, g_st.as_ref().unwrap(), &fake_g);
        assert_eq!(reset, Some(false));
    }

    // レシピ見本エディタでは check_lut_exportable / export_lut_cube ともに拒否
    env.engine.close_editor();
    let recipe_err_item = env.add_rgb8_item_rgb(8, 8, &[70, 90, 110]);
    let runtime = env.engine.runtime().unwrap();
    let base_g = kura_engine::Graph::new_single();
    let recipe = recipes::create_from_editor(
        env.lib.db(),
        runtime,
        "Sample Recipe",
        "",
        EditorPick {
            graph: &base_g,
            keep: &[],
            with_format: false,
            bindings: vec![],
            pre_steps: vec![],
        },
    )
    .unwrap();
    let sample_open = open_recipe(
        &env.env(),
        &OpenRequest {
            item_id: recipe_err_item,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
        recipe,
    )
    .unwrap();
    assert!(check_lut_exportable(&env.env(), &sample_open.session).is_err());
    assert!(
        export_lut_cube(
            &env.env(),
            &sample_open.session,
            &env.dir.path().join("sample.cube"),
            17,
            None,
        )
        .is_err()
    );
    env.engine.close_editor();
}
