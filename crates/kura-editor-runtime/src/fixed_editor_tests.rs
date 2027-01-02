//! 固定の素材（`InputRole::Fixed`）のエディタ固定素材プール結合テスト（M20 段 7。S29）。

use std::sync::Arc;

use crate::{
    self as editor, AudioViewport, CompareViewOutcome, EditorEnv, EditorError, HistogramTarget,
    ImageCompare, ImageViewport, OpenRequest, SaveMode, Step, ViewOutcome, Viewport,
};
use kura_core::edit::drafts;
use kura_core::edit::versions;
use kura_core::import::{ImportInput, ImportOptions, ImportResult, start_import};
use kura_core::library::{Library, ledger};
use kura_core_test_support::{
    DAY, EditTestEnv as Env, FakeEngineFactory, WAIT, add_item, assert_consistent, assert_done,
    base_of, count, doc, flip, head,
};
use kura_engine::codec::CodecSet;
use kura_engine::doc::{DecodeOptions, InputId, WorkingColorSpace};
use kura_engine::imaging::color::{ColorSpace, standard_icc};
use kura_engine::session::{CommitMode, Edit, SubgraphNode, SubgraphPort, SubgraphSplice};
use kura_engine::testgen::InputGen;
use kura_engine::value::{Image, PixelFormat};
use kura_engine::{NoMonitor, Value};
use serde_json::json;

fn png_sized(w: u32, h: u32, seed: u64) -> Vec<u8> {
    let value = InputGen::PixelSprite {
        w,
        h,
        fmt: PixelFormat::Rgba8,
        seed,
    }
    .generate()
    .unwrap();
    CodecSet::pinned()
        .encode_bytes(&value, "png", &json!({}), &NoMonitor)
        .unwrap()
        .0
}

fn display_p3_png(w: u32, h: u32, seed: u64) -> Vec<u8> {
    let Value::Image(img) = InputGen::PixelSprite {
        w,
        h,
        fmt: PixelFormat::Rgba8,
        seed,
    }
    .generate()
    .unwrap() else {
        unreachable!()
    };
    let mut meta = img.meta.clone();
    meta.icc = Some(standard_icc(ColorSpace::DisplayP3).clone());
    let val = Value::Image(Arc::new(Image {
        px: img.px.clone(),
        meta,
    }));
    CodecSet::pinned()
        .encode_bytes(&val, "png", &json!({}), &NoMonitor)
        .unwrap()
        .0
}

fn trash_and_empty(lib: &Library, ids: &[i64]) {
    let ids = ids.to_vec();
    lib.db()
        .write(move |tx| kura_core::items::trash(tx, &ids, 5).map(|_| ()))
        .unwrap();
    let emptied = lib.empty_trash().unwrap();
    assert_eq!(emptied.failed, 0);
}

fn read_item_bytes(lib: &Library, item_id: i64) -> Vec<u8> {
    let h = head(lib, item_id);
    std::fs::read(lib.layout().content_path(&h.hash, &h.ext)).unwrap()
}

fn blob_exists(lib: &Library, hash: &[u8; 32]) -> bool {
    let h = *hash;
    lib.db()
        .read(move |c| ledger::id_of(c, &h))
        .unwrap()
        .is_some()
}

fn gc_version(env: &Env, item_id: i64, version: i64) {
    let replaced_at = env
        .lib
        .db()
        .read(move |c| versions::get(c, item_id, version))
        .unwrap()
        .unwrap()
        .replaced_at
        .unwrap();
    let rec = env.gc_at(Some(replaced_at + 8 * DAY));
    assert_done(&rec);
}

/// S29：エディタの固定素材プール貫通テスト。
#[test]
fn s29_editor_fixed_pool_end_to_end() {
    let env = Env::new();
    let (a, _, _) = env.png(80);
    let (b, hash_b, _) = env.png(81);
    let p3_bytes = display_p3_png(16, 16, 82);
    let (c, hash_c) = add_item(&env.lib, &p3_bytes, "png", "広色域P3スタンプ");

    let eenv = EditorEnv {
        storage: env.lib.editor_storage(),
        jobs: &env.jobs,
        engine: &env.engine,
    };
    let ivp = ImageViewport {
        scale: 1.0,
        interacting: false,
        rect: None,
        frame: 0,
        focus: None,
    };
    let vp = Viewport::Image(ivp.clone());

    let opened = editor::open(
        &eenv,
        &OpenRequest {
            item_id: a,
            from_draft: false,
            flatten_layers: false,
            viewport: vp.clone(),
        },
    )
    .unwrap();
    let sid = opened.session.clone();
    assert_eq!(
        editor::head_graph(&eenv, &sid).unwrap().working_color_space,
        Some(WorkingColorSpace::Srgb)
    );

    let added_b = editor::add_fixed_item(&eenv, &sid, b, DecodeOptions::default()).unwrap();
    assert_eq!(added_b.input_id, InputId(1));
    assert_eq!(added_b.hash, hash_b);
    assert_eq!(
        editor::head_graph(&eenv, &sid).unwrap().working_color_space,
        Some(WorkingColorSpace::Srgb)
    );
    let reused_b = editor::add_fixed_input(&eenv, &sid, hash_b, DecodeOptions::default()).unwrap();
    assert_eq!(reused_b.input_id, InputId(1));

    let added_c = editor::add_fixed_input(&eenv, &sid, hash_c, DecodeOptions::default()).unwrap();
    assert_eq!(added_c.input_id, InputId(2));
    assert_eq!(
        editor::head_graph(&eenv, &sid).unwrap().working_color_space,
        Some(WorkingColorSpace::DisplayP3)
    );

    let blend_b = Edit::InsertSubgraph {
        nodes: vec![SubgraphNode {
            op: "layer.blend".into(),
            v: 1,
            inputs: vec![
                SubgraphPort::Input { id: InputId(0) },
                SubgraphPort::Input { id: InputId(1) },
            ],
            params: json!({ "mode": "normal", "opacity": 0.7, "offset": { "x": 2, "y": 1 } }),
            enabled: true,
            seed: None,
        }],
        splice: Some(SubgraphSplice::Output {
            output: kura_engine::doc::OutputId(0),
            new_index: 0,
        }),
    };
    let step1 = editor::step(
        &eenv,
        &sid,
        vec![Step::Commit {
            edit: blend_b,
            mode: CommitMode::Step,
        }],
        &vp,
    )
    .unwrap();
    assert!(step1.rejected.is_none());
    assert!(matches!(step1.view, ViewOutcome::Shown(_)));
    let _blend_node = step1.created[0];

    let step2 = editor::step(
        &eenv,
        &sid,
        vec![Step::Commit {
            edit: Edit::AddNode {
                at: 1,
                op: "adjust.levels".into(),
                v: 1,
                params: json!({}),
                seed: None,
                extra_inputs: Vec::new(),
            },
            mode: CommitMode::Step,
        }],
        &vp,
    )
    .unwrap();
    assert!(step2.rejected.is_none());
    let levels_node = step2.created[0];

    assert!(editor::sample(&eenv, &sid, 0, 5, 5).unwrap().is_some());
    assert!(
        editor::histogram_target(&eenv, &sid, 0, HistogramTarget::Output)
            .unwrap()
            .is_some()
    );
    assert!(matches!(
        editor::compare_view(&eenv, &sid, &ivp, ImageCompare::Original).unwrap(),
        CompareViewOutcome::Shown(_)
    ));
    let auto_res = editor::step(
        &eenv,
        &sid,
        vec![Step::AutoAdjust { node: levels_node }],
        &vp,
    )
    .unwrap();
    assert!(auto_res.rejected.is_none());

    let rm_unused = editor::step(
        &eenv,
        &sid,
        vec![Step::Commit {
            edit: Edit::RemoveUnusedInputs {},
            mode: CommitMode::Step,
        }],
        &vp,
    )
    .unwrap();
    assert!(rm_unused.rejected.is_none());
    assert_eq!(editor::head_graph(&eenv, &sid).unwrap().inputs.len(), 2);

    let undone = editor::step(&eenv, &sid, vec![Step::Undo], &vp).unwrap();
    assert!(undone.rejected.is_none());
    assert!(matches!(undone.view, ViewOutcome::Shown(_)));
    assert_eq!(editor::head_graph(&eenv, &sid).unwrap().inputs.len(), 3);

    let redone = editor::step(&eenv, &sid, vec![Step::Redo], &vp).unwrap();
    assert!(redone.rejected.is_none());
    assert_eq!(editor::prune_fixed_pool(&eenv, &sid).unwrap(), 0);
    let undone2 = editor::step(&eenv, &sid, vec![Step::Undo], &vp).unwrap();
    assert!(matches!(undone2.view, ViewOutcome::Shown(_)));
    let redone2 = editor::step(&eenv, &sid, vec![Step::Redo], &vp).unwrap();
    assert!(redone2.rejected.is_none());

    editor::close(&env.engine, &sid);
    let usage = env.engine.runtime().unwrap().budget().usage().unwrap();
    assert_eq!(
        (usage.reserved, usage.interactive, usage.standing),
        (0, 0, 0)
    );

    assert!(env.lib.db().read(|c| drafts::get(c, a)).unwrap().is_some());
    assert_eq!(count(&env.lib, "SELECT count(*) FROM edit_draft_blobs"), 1);

    trash_and_empty(&env.lib, &[b, c]);
    assert!(blob_exists(&env.lib, &hash_b));
    assert!(!blob_exists(&env.lib, &hash_c));
    assert_consistent(&env.lib);

    let reopened = editor::open(
        &eenv,
        &OpenRequest {
            item_id: a,
            from_draft: true,
            flatten_layers: false,
            viewport: vp.clone(),
        },
    )
    .unwrap();
    assert!(reopened.draft.opened);
    assert!(matches!(reopened.outcome.view, ViewOutcome::Shown(_)));
    let sid2 = reopened.session.clone();
    let saved = editor::save(&eenv, &sid2, SaveMode::Overwrite, None).unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_done(&env.jobs.get(saved.job).unwrap());
    let saved_bytes = read_item_bytes(&env.lib, a);
    editor::close(&env.engine, &sid2);
    let usage = env.engine.runtime().unwrap().budget().usage().unwrap();
    assert_eq!(
        (usage.reserved, usage.interactive, usage.standing),
        (0, 0, 0)
    );

    let ow = env.save(
        a,
        base_of(&env.lib, a),
        kura_core::edit::save::SaveAction::Overwrite {
            graph: doc(&[flip("vertical")], None),
        },
    );
    assert_done(&ow);
    gc_version(&env, a, 1);
    let rev = env.save(
        a,
        base_of(&env.lib, a),
        kura_core::edit::save::SaveAction::Revert { to: 1 },
    );
    assert_done(&rev);
    assert_eq!(read_item_bytes(&env.lib, a), saved_bytes);
    assert_consistent(&env.lib);
}

/// 回帰テスト（C1 + M2 + M3 + Minor 2）：固定素材 Undo/prune/色空間/予算/音声ガード。
#[test]
fn s29_editor_fixed_pool_undo_prune_color_space_budget_and_audio_guards() {
    {
        let env = Env::new();
        let (a, _, _) = env.png(140);
        let p3_1 = display_p3_png(16, 16, 141);
        let (p1, hash_p1) = add_item(&env.lib, &p3_1, "png", "P3スタンプ1");
        let p3_2 = display_p3_png(16, 16, 142);
        let (_p2, hash_p2) = add_item(&env.lib, &p3_2, "png", "P3スタンプ2");

        let eenv = EditorEnv {
            storage: env.lib.editor_storage(),
            jobs: &env.jobs,
            engine: &env.engine,
        };
        let vp = Viewport::Image(ImageViewport {
            scale: 1.0,
            interacting: false,
            rect: None,
            frame: 0,
            focus: None,
        });

        let opened = editor::open(
            &eenv,
            &OpenRequest {
                item_id: a,
                from_draft: false,
                flatten_layers: false,
                viewport: vp.clone(),
            },
        )
        .unwrap();
        let sid = opened.session.clone();
        assert_eq!(
            editor::head_graph(&eenv, &sid).unwrap().working_color_space,
            Some(WorkingColorSpace::Srgb)
        );

        let added =
            editor::add_fixed_input(&eenv, &sid, hash_p1, DecodeOptions::default()).unwrap();
        assert_eq!(added.input_id, InputId(1));
        assert_eq!(
            editor::head_graph(&eenv, &sid).unwrap().working_color_space,
            Some(WorkingColorSpace::DisplayP3)
        );
        let rev_after_add = added.status.rev;

        let reused =
            editor::add_fixed_input(&eenv, &sid, hash_p1, DecodeOptions::default()).unwrap();
        assert_eq!(reused.status.rev, rev_after_add);

        let u1 = editor::step(&eenv, &sid, vec![Step::Undo], &vp).unwrap();
        assert!(u1.rejected.is_none());
        let g_undone = editor::head_graph(&eenv, &sid).unwrap();
        assert_eq!(g_undone.inputs.len(), 1);
        assert_eq!(g_undone.working_color_space, Some(WorkingColorSpace::Srgb));
        assert!(!u1.status.can_undo);

        let r1 = editor::step(&eenv, &sid, vec![Step::Redo], &vp).unwrap();
        assert!(r1.rejected.is_none());
        let g_redone = editor::head_graph(&eenv, &sid).unwrap();
        assert_eq!(g_redone.inputs.len(), 2);
        assert_eq!(
            g_redone.working_color_space,
            Some(WorkingColorSpace::DisplayP3)
        );

        let rm = editor::step(
            &eenv,
            &sid,
            vec![Step::Commit {
                edit: Edit::RemoveUnusedInputs {},
                mode: CommitMode::Step,
            }],
            &vp,
        )
        .unwrap();
        assert!(rm.rejected.is_none());
        assert_eq!(editor::head_graph(&eenv, &sid).unwrap().inputs.len(), 1);
        trash_and_empty(&env.lib, &[p1]);
        assert!(!blob_exists(&env.lib, &hash_p1));

        assert_eq!(editor::prune_fixed_pool(&eenv, &sid).unwrap(), 0);
        let back_to_p1 = editor::step(&eenv, &sid, vec![Step::Undo], &vp).unwrap();
        assert!(back_to_p1.rejected.is_none());
        assert!(matches!(back_to_p1.view, ViewOutcome::Shown(_)));
        assert_eq!(editor::head_graph(&eenv, &sid).unwrap().inputs.len(), 2);

        editor::step(&eenv, &sid, vec![Step::Undo], &vp).unwrap();
        assert_eq!(editor::prune_fixed_pool(&eenv, &sid).unwrap(), 0);
        editor::step(
            &eenv,
            &sid,
            vec![Step::Commit {
                edit: Edit::AddNode {
                    at: 0,
                    op: "image.flip".into(),
                    v: 1,
                    params: json!({ "axis": "horizontal" }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            }],
            &vp,
        )
        .unwrap();
        assert_eq!(editor::prune_fixed_pool(&eenv, &sid).unwrap(), 1);
        assert_eq!(editor::prune_fixed_pool(&eenv, &sid).unwrap(), 0);
        editor::close(&env.engine, &sid);
        drafts::discard_in(&env.lib, a).unwrap();

        let p3_base_bytes = display_p3_png(16, 16, 143);
        let (p3_item, _) = add_item(&env.lib, &p3_base_bytes, "png", "P3元画像");
        let op = editor::open(
            &eenv,
            &OpenRequest {
                item_id: p3_item,
                from_draft: false,
                flatten_layers: false,
                viewport: vp.clone(),
            },
        )
        .unwrap();
        assert_eq!(
            editor::head_graph(&eenv, &op.session)
                .unwrap()
                .working_color_space,
            Some(WorkingColorSpace::DisplayP3)
        );
        editor::step(
            &eenv,
            &op.session,
            vec![Step::Commit {
                edit: Edit::SetWorkingColorSpace {
                    color_space: Some(WorkingColorSpace::Srgb),
                },
                mode: CommitMode::Step,
            }],
            &vp,
        )
        .unwrap();
        let saved = editor::save(&eenv, &op.session, SaveMode::Overwrite, None).unwrap();
        assert!(env.jobs.wait_idle(WAIT));
        assert_done(&env.jobs.get(saved.job).unwrap());
        editor::close(&env.engine, &op.session);

        let op2 = editor::open(
            &eenv,
            &OpenRequest {
                item_id: p3_item,
                from_draft: false,
                flatten_layers: false,
                viewport: vp.clone(),
            },
        )
        .unwrap();
        assert_eq!(
            editor::head_graph(&eenv, &op2.session)
                .unwrap()
                .working_color_space,
            Some(WorkingColorSpace::Srgb)
        );
        editor::add_fixed_input(&eenv, &op2.session, hash_p2, DecodeOptions::default()).unwrap();
        assert_eq!(
            editor::head_graph(&eenv, &op2.session)
                .unwrap()
                .working_color_space,
            Some(WorkingColorSpace::Srgb),
            "明示 Srgb で保存した文書を再オープン後に P3 固定素材を追加しても勝手に DisplayP3 へ上書きしない"
        );
        editor::close(&env.engine, &op2.session);
        drafts::discard_in(&env.lib, p3_item).unwrap();
        assert_consistent(&env.lib);
    }

    {
        let env = Env::with(FakeEngineFactory::default().with_budget(2 << 20));
        let (a, _, _) = env.png(150);
        let big_png = png_sized(1024, 1024, 151);
        let (_, hash_big) = add_item(&env.lib, &big_png, "png", "巨大スタンプ");
        let eenv = EditorEnv {
            storage: env.lib.editor_storage(),
            jobs: &env.jobs,
            engine: &env.engine,
        };
        let vp = Viewport::Image(ImageViewport {
            scale: 1.0,
            interacting: false,
            rect: None,
            frame: 0,
            focus: None,
        });
        let opened = editor::open(
            &eenv,
            &OpenRequest {
                item_id: a,
                from_draft: false,
                flatten_layers: false,
                viewport: vp,
            },
        )
        .unwrap();
        let err =
            editor::add_fixed_input(&eenv, &opened.session, hash_big, DecodeOptions::default())
                .unwrap_err();
        assert!(matches!(err, EditorError::TooLarge(_)), "{err:?}");
        editor::close(&env.engine, &opened.session);
        assert_consistent(&env.lib);
    }
    {
        let env = Env::new();
        let (_, hash_stamp, _) = env.png(152);
        let wav_val = InputGen::Sine {
            rate: 8000,
            channels: 1,
            frames: 800,
            freq: 440,
            loop_range: None,
        }
        .generate()
        .unwrap();
        let (wav_bytes, _) = CodecSet::pinned()
            .encode_bytes(&wav_val, "wav", &json!({}), &NoMonitor)
            .unwrap();
        let src_dir = tempfile::tempdir().unwrap();
        let wav_path = src_dir.path().join("short.wav");
        std::fs::write(&wav_path, &wav_bytes).unwrap();
        let imp = start_import(
            &env.jobs,
            &ImportInput {
                paths: vec![wav_path],
                options: ImportOptions::default(),
            },
        )
        .unwrap();
        assert!(env.jobs.wait_idle(WAIT));
        let imp_rec = env.jobs.get(imp).unwrap();
        assert_done(&imp_rec);
        let imp_res: ImportResult =
            serde_json::from_str(imp_rec.result_json.as_deref().unwrap()).unwrap();
        assert_eq!(imp_res.added, 1);
        let audio_id: i64 = env
            .lib
            .db()
            .read(|c| {
                Ok(c.query_row(
                    "SELECT id FROM items WHERE kind = 'audio' LIMIT 1",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        let eenv = EditorEnv {
            storage: env.lib.editor_storage(),
            jobs: &env.jobs,
            engine: &env.engine,
        };
        let vp = Viewport::Audio(AudioViewport::idle());
        let opened = editor::open(
            &eenv,
            &OpenRequest {
                item_id: audio_id,
                from_draft: false,
                flatten_layers: false,
                viewport: vp,
            },
        )
        .unwrap();
        let err =
            editor::add_fixed_input(&eenv, &opened.session, hash_stamp, DecodeOptions::default())
                .unwrap_err();
        assert!(matches!(err, EditorError::Invalid { .. }), "{err:?}");
        editor::close(&env.engine, &opened.session);
        assert_consistent(&env.lib);
    }
}
