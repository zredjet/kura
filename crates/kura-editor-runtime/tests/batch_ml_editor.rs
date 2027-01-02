//! 一括加工とエディタの ML 結合テスト（M32a: input_key 一致・予算デッドロック回避・Fixed 入力バインディング）。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kura_core::edit::batch::{
    BatchHandler, BatchMode, BatchRequest, Precheck, PrecheckCx, RecipeSource, precheck,
    start_batch,
};
use kura_core::edit::ml_assets::{self, NewMlAsset};
use kura_core::edit::recipes;
use kura_core::edit::save::EditHandler;
use kura_core::edit::{ENGINE_WORK_DIR, EngineFactory, EngineServices, GcHandler, RuntimeConfig};
use kura_core::jobs::{JobKind, JobManager, JobRecord};
use kura_core::library::Library;
use kura_core::ml_worker::{
    MlGeneratedMask, MlMaskOutcome, MlMaskProvider, MlMaskRequest, MlWorkerError,
};
use kura_core_test_support::{
    FakeEngineFactory, TestClock, WAIT, add_item, assert_consistent, assert_done, head,
};
use kura_editor_runtime::{
    self as editor, EditorEnv, MlRemoveBgTarget, MlStepOutcome, OpenRequest, SaveMode, ViewInfo,
    ViewOutcome, Viewport,
};
use kura_engine::codec::CodecSet;
use kura_engine::doc::{DecodeOptions, InputId, Node, NodeId, PortRef};
use kura_engine::recipe::{Binding, Recipe, RecipeKind, SettingKey, Source};
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster};
use kura_engine::{Graph, Monitor, NoMonitor, Shape, Value};
use serde_json::json;

struct Factory {
    inner: FakeEngineFactory,
    budget: Option<u64>,
    bulk_threads: Option<usize>,
}

impl EngineFactory for Factory {
    fn runtime_config(&self) -> RuntimeConfig {
        let mut cfg = self.inner.runtime_config();
        if let Some(budget) = self.budget {
            cfg.budget = Some(budget);
        }
        if let Some(threads) = self.bulk_threads {
            cfg.bulk_threads = Some(threads);
        }
        cfg
    }

    fn codecs(&self, work_dir: &Path) -> CodecSet {
        self.inner.codecs(work_dir)
    }

    fn ml_mask_provider(&self) -> Option<Arc<dyn MlMaskProvider>> {
        self.inner.ml_mask_provider()
    }
}

struct BatchEnv {
    _dir: tempfile::TempDir,
    lib: Arc<Library>,
    engine: Arc<EngineServices>,
    jobs: Arc<JobManager>,
}

impl BatchEnv {
    fn with_ml(provider: Arc<dyn MlMaskProvider>, budget: Option<u64>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let lib = Arc::new(Library::create(&dir.path().join("L")).unwrap());
        let inner = FakeEngineFactory::default().with_ml_provider(provider);
        let factory = Factory {
            inner,
            budget,
            bulk_threads: Some(1),
        };
        let engine = Arc::new(EngineServices::new(
            Arc::new(factory),
            lib.layout().staging_dir().join(ENGINE_WORK_DIR),
        ));
        let clock = TestClock::default();
        let jobs = Arc::new(
            JobManager::new(
                lib.clone(),
                vec![
                    (JobKind::Edit, Arc::new(EditHandler::new(engine.clone()))),
                    (JobKind::Batch, Arc::new(BatchHandler::new(engine.clone()))),
                    (
                        JobKind::Gc,
                        Arc::new(GcHandler::new(engine.clone(), clock.gc())),
                    ),
                ],
                Arc::new(|_| {}),
            )
            .unwrap(),
        );
        jobs.start().unwrap();
        Self {
            _dir: dir,
            lib,
            engine,
            jobs,
        }
    }

    fn png(&self, seed: u64) -> (i64, Vec<u8>) {
        let bytes = kura_core_test_support::sprite(seed);
        let (id, _) = add_item(&self.lib, &bytes, "png", &format!("絵{seed}"));
        (id, bytes)
    }

    fn start(&self, recipe: i64, items: &[i64], mode: BatchMode, include_drafts: bool) -> i64 {
        start_batch(
            self.lib.db(),
            &self.jobs,
            &self.engine,
            &BatchRequest {
                source: RecipeSource::Recipe(recipe),
                items: items.to_vec(),
                mode,
                include_drafts,
            },
        )
        .unwrap()
    }

    fn run(&self, recipe: i64, items: &[i64], mode: BatchMode) -> JobRecord {
        let id = self.start(recipe, items, mode, false);
        assert!(self.jobs.wait_idle(WAIT));
        self.jobs.get(id).unwrap()
    }
}

fn env_row_state(env: &BatchEnv, job_id: i64, item_id: i64) -> String {
    env.lib
        .db()
        .read(|c| {
            c.query_row(
                "SELECT state FROM batch_items WHERE job_id = ?1 AND item_id = ?2",
                [job_id, item_id],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .unwrap()
}

fn precheck_of(
    env: &BatchEnv,
    source: RecipeSource,
    items: &[i64],
    mode: BatchMode,
    include_drafts: bool,
) -> Precheck {
    let canceled = AtomicBool::new(false);
    let progress = |_n: u64, _total: u64| {};
    precheck(
        &env.lib,
        &env.engine,
        &BatchRequest {
            source,
            items: items.to_vec(),
            mode,
            include_drafts,
        },
        &PrecheckCx {
            canceled: &canceled,
            progress: &progress,
        },
    )
    .unwrap()
}

struct FakeBatchMlProvider {
    calls: Arc<AtomicUsize>,
    outcome: Mutex<Box<dyn Fn(u32, u32) -> MlMaskOutcome + Send>>,
}

impl FakeBatchMlProvider {
    fn fixed_box() -> (Self, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let provider = Self {
            calls: calls.clone(),
            outcome: Mutex::new(Box::new(|w, h| {
                let mut pixels = vec![0u8; (w * h) as usize];
                let x0 = w / 4;
                let x1 = (w * 3 / 4).max(x0 + 1).min(w);
                let y0 = h / 4;
                let y1 = (h * 3 / 4).max(y0 + 1).min(h);
                for y in y0..y1 {
                    for x in x0..x1 {
                        pixels[(y * w + x) as usize] = 255;
                    }
                }
                let px = Raster::from_rows(w, h, PixelFormat::Gray8, None, &pixels).unwrap();
                let val = Value::Image(Arc::new(Image {
                    px,
                    meta: ImageMeta::default(),
                }));
                let png_bytes = CodecSet::pinned()
                    .encode_bytes(&val, "png", &json!({}), &NoMonitor)
                    .unwrap()
                    .0;
                MlMaskOutcome::Generated(MlGeneratedMask {
                    png_bytes,
                    width: w,
                    height: h,
                    non_zero_pixels: ((x1 - x0) * (y1 - y0)) as u64,
                    os_version: "test-os".into(),
                    compute_device: "Fake ML".into(),
                    elapsed_ms: 1,
                })
            })),
        };
        (provider, calls)
    }
}

impl MlMaskProvider for FakeBatchMlProvider {
    fn generate_mask(
        &self,
        req: MlMaskRequest,
        _mon: &dyn Monitor,
    ) -> std::result::Result<MlMaskOutcome, MlWorkerError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok((self.outcome.lock().unwrap())(req.width, req.height))
    }
}

#[test]
fn ml_batch_matches_editor_input_key_and_invalidates_corrupt_cache() {
    let (provider, calls) = FakeBatchMlProvider::fixed_box();
    let env = BatchEnv::with_ml(Arc::new(provider), None);
    let (item_a, png_a) = env.png(321);
    let (item_b, _) = add_item(
        &env.lib,
        &{
            let mut out = Vec::with_capacity(png_a.len() + 16);
            let split = png_a.len() - 12;
            out.extend_from_slice(&png_a[..split]);
            let data = b"c\0x";
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            out.extend_from_slice(b"tEXt");
            out.extend_from_slice(data);
            let mut crc = 0xffff_ffffu32;
            for &b in &out[out.len() - 4 - data.len()..] {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    crc = if crc & 1 != 0 {
                        (crc >> 1) ^ 0xedb8_8320
                    } else {
                        crc >> 1
                    };
                }
            }
            out.extend_from_slice(&(!crc).to_be_bytes());
            out.extend_from_slice(&png_a[split..]);
            out
        },
        "png",
        "複製",
    );

    let mut g = Graph::new_single();
    let slot_digest = kura_engine::recipe::ml_slot_digest("subject_mask");
    g.inputs.push(kura_engine::doc::InputSlot {
        id: InputId(1),
        role: kura_engine::doc::InputRole::Fixed { hash: slot_digest },
        decode: DecodeOptions::default(),
    });
    g.nodes.push(Node {
        id: NodeId(1),
        op: "mask.erase".into(),
        v: 1,
        params: json!({ "opacity": 1.0 }),
        inputs: vec![
            PortRef::Input { id: InputId(0) },
            PortRef::Input { id: InputId(1) },
        ],
        seed: 0,
        enabled: true,
        meta: None,
    });
    g.next_id = 2;
    g.outputs[0].from = PortRef::Node { id: NodeId(1) };
    let recipe = Recipe {
        name: "ML 消し".into(),
        description: String::new(),
        kind: RecipeKind::Each,
        graph: g,
        bindings: Vec::new(),
        ml_inputs: vec![kura_engine::recipe::MlInputSlot {
            slot: "subject_mask".into(),
            generator: "vision.foreground/1".into(),
            params_json: json!({}),
            decode: DecodeOptions::default(),
        }],
        pre_steps: Vec::new(),
    };
    let rec_id = env
        .lib
        .db()
        .write(move |tx| recipes::insert(tx, &recipe, 1))
        .unwrap();

    let job1 = env.run(rec_id, &[item_a], BatchMode::Overwrite);
    assert_done(&job1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let eenv = EditorEnv {
        storage: env.lib.editor_storage(),
        jobs: &env.jobs,
        engine: &env.engine,
    };
    let opened = editor::open(
        &eenv,
        &OpenRequest {
            item_id: item_a,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    let ViewOutcome::Shown(ViewInfo::Image(iv)) = opened.outcome.view else {
        panic!("画像表示になっていません: {:?}", opened.outcome.view);
    };
    let ml_layer = iv
        .layers
        .as_ref()
        .and_then(|t| t.layers.iter().find(|l| l.ml_mask_generator.is_some()));
    assert!(
        ml_layer.is_some(),
        "ML マスク由来レイヤーが認識されること: {:?}",
        iv.layers
    );
    assert!(!ml_layer.unwrap().ml_mask_stale);
    editor::close(&env.engine, &opened.session);

    let (mask_hash, mask_ext): (Vec<u8>, String) = env
        .lib
        .db()
        .read(|c| {
            c.query_row(
                "SELECT b.hash, b.ext FROM edit_ml_assets a JOIN blobs b ON b.id = a.blob_id LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(Into::into)
        })
        .unwrap();
    let h: [u8; 32] = mask_hash.try_into().unwrap();
    let mask_path = env.lib.layout().content_path(&h, &mask_ext);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&mask_path, std::fs::Permissions::from_mode(0o644));
    }
    std::fs::write(&mask_path, b"corrupt-png-bytes").unwrap();

    let job2 = env.run(rec_id, &[item_b], BatchMode::Overwrite);
    assert_done(&job2);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let state_b = env_row_state(&env, job2.id, item_b);
    assert!(matches!(state_b.as_str(), "saved" | "existing"));
    let repaired_bytes = std::fs::read(&mask_path).unwrap();
    assert_eq!(*blake3::hash(&repaired_bytes).as_bytes(), h);
    assert!(
        CodecSet::pinned()
            .shape_path(
                &mask_path,
                "png",
                &DecodeOptions::default(),
                &kura_engine::Limits::default()
            )
            .is_ok_and(|(s, _)| matches!(
                s,
                Shape::Image {
                    fmt: PixelFormat::Gray8,
                    ..
                }
            ))
    );
    assert_consistent(&env.lib);

    let fresh_mask = {
        let px = Raster::from_rows(2, 2, PixelFormat::Gray8, None, &[10, 200, 200, 10]).unwrap();
        let val = Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        }));
        CodecSet::pinned()
            .encode_bytes(&val, "png", &json!({}), &NoMonitor)
            .unwrap()
            .0
    };
    let orphan_hit = ml_assets::register_png(
        &env.lib,
        &fresh_mask,
        &NewMlAsset {
            generator: "vision.foreground/1",
            params_json: "{}",
            input_digest: [0x77; 32],
            input_key: [0x88; 32],
            os_version: "test",
            compute_device: "fake",
        },
    )
    .unwrap();
    let orphan_hash = orphan_hit.record.hash;
    let orphan_ext = orphan_hit.record.ext.clone();
    drop(orphan_hit);
    let orphan_path = env.lib.layout().content_path(&orphan_hash, &orphan_ext);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&orphan_path, std::fs::Permissions::from_mode(0o644));
    }
    std::fs::write(&orphan_path, b"corrupt-again").unwrap();
    let hit_none = ml_assets::lookup_cached(
        &env.lib,
        &[0x77; 32],
        "vision.foreground/1",
        "{}",
        &[0x99; 32],
    )
    .unwrap();
    assert!(hit_none.is_none());
    assert!(!orphan_path.exists());
    assert_eq!(
        env.lib
            .db()
            .read(kura_core::library::ledger::unreferenced)
            .unwrap(),
        0
    );
    assert_consistent(&env.lib);
}

#[test]
fn ml_batch_open_editor_reserved_budget_no_deadlock() {
    let (provider, _) = FakeBatchMlProvider::fixed_box();
    let env = BatchEnv::with_ml(Arc::new(provider), Some(70 << 20));
    let rt = env.engine.runtime().unwrap().clone();
    let mut g = Graph::new_single();
    let slot_digest = kura_engine::recipe::ml_slot_digest("subject_mask");
    g.inputs.push(kura_engine::doc::InputSlot {
        id: InputId(1),
        role: kura_engine::doc::InputRole::Fixed { hash: slot_digest },
        decode: DecodeOptions::default(),
    });
    g.nodes.push(Node {
        id: NodeId(1),
        op: "mask.erase".into(),
        v: 1,
        params: json!({ "opacity": 1.0 }),
        inputs: vec![
            PortRef::Input { id: InputId(0) },
            PortRef::Input { id: InputId(1) },
        ],
        seed: 0,
        enabled: true,
        meta: None,
    });
    g.nodes.push(Node {
        id: NodeId(2),
        op: "image.crop".into(),
        v: 1,
        params: json!({ "rect": { "x": 0, "y": 0, "w": 64, "h": 64 } }),
        inputs: vec![PortRef::Node { id: NodeId(1) }],
        seed: 0,
        enabled: true,
        meta: None,
    });
    g.next_id = 3;
    g.outputs[0].from = PortRef::Node { id: NodeId(2) };
    let recipe = Recipe {
        name: "ML 消し（予算）".into(),
        description: String::new(),
        kind: RecipeKind::Each,
        graph: g,
        bindings: Vec::new(),
        ml_inputs: vec![kura_engine::recipe::MlInputSlot {
            slot: "subject_mask".into(),
            generator: "vision.foreground/1".into(),
            params_json: json!({}),
            decode: DecodeOptions::default(),
        }],
        pre_steps: Vec::new(),
    };
    let rec_id = env
        .lib
        .db()
        .write(move |tx| recipes::insert(tx, &recipe, 1))
        .unwrap();

    let (ed_item, _) = env.png(401);
    let big_png = {
        let px = Raster::from_rows(
            2048,
            2048,
            PixelFormat::Rgba8,
            None,
            &vec![200u8; 2048 * 2048 * 4],
        )
        .unwrap();
        let val = Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        }));
        CodecSet::pinned()
            .encode_bytes(&val, "png", &json!({}), &NoMonitor)
            .unwrap()
            .0
    };
    let (big_item, _) = add_item(&env.lib, &big_png, "png", "大きい画像");

    let eenv = EditorEnv {
        storage: env.lib.editor_storage(),
        jobs: &env.jobs,
        engine: &env.engine,
    };
    let opened = editor::open(
        &eenv,
        &OpenRequest {
            item_id: ed_item,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    assert_eq!(rt.budget().usage().unwrap().reserved, 35 << 20);

    let jid = env.start(rec_id, &[big_item], BatchMode::Overwrite, false);
    std::thread::sleep(Duration::from_millis(120));

    let ed_out = editor::ml_remove_background(
        &eenv,
        &opened.session,
        MlRemoveBgTarget::Background,
        &Viewport::whole(),
    )
    .unwrap();
    assert!(matches!(ed_out, MlStepOutcome::Applied { .. }));

    editor::close(&env.engine, &opened.session);
    assert!(env.jobs.wait_idle(Duration::from_secs(30)));
    assert_done(&env.jobs.get(jid).unwrap());
    assert_eq!(env_row_state(&env, jid, big_item), "saved");
    assert_consistent(&env.lib);
}

#[test]
fn ml_batch_with_bindings_on_edited_head_with_fixed_input_saves() {
    let (provider, calls) = FakeBatchMlProvider::fixed_box();
    let env = BatchEnv::with_ml(Arc::new(provider), None);

    let png = {
        let px =
            Raster::from_rows(16, 16, PixelFormat::Rgba8, None, &vec![200u8; 16 * 16 * 4]).unwrap();
        let val = Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        }));
        CodecSet::pinned()
            .encode_bytes(&val, "png", &json!({}), &NoMonitor)
            .unwrap()
            .0
    };
    let (edited, _) = add_item(&env.lib, &png, "png", "編集済み画像");
    let eenv = EditorEnv {
        storage: env.lib.editor_storage(),
        jobs: &env.jobs,
        engine: &env.engine,
    };
    let opened = editor::open(
        &eenv,
        &OpenRequest {
            item_id: edited,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    let ed_out = editor::ml_remove_background(
        &eenv,
        &opened.session,
        MlRemoveBgTarget::Background,
        &Viewport::whole(),
    )
    .unwrap();
    assert!(matches!(ed_out, MlStepOutcome::Applied { .. }));
    let save_started = editor::save(&eenv, &opened.session, SaveMode::Overwrite, None).unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_done(&env.jobs.get(save_started.job).unwrap());
    editor::close(eenv.engine, &opened.session);
    assert!(head(&env.lib, edited).version >= 1);

    env.lib
        .db()
        .write(move |tx| {
            let now = kura_core::time::now_ms();
            kura_core::asset::set_settings(
                tx,
                &[edited],
                &kura_core::asset::SettingsPatch {
                    grid: Some(kura_core::asset::Change::Set(
                        kura_core::asset::GridSetting {
                            cell_w: 8,
                            cell_h: 8,
                            offset_x: 0,
                            offset_y: 0,
                            gap_x: 0,
                            gap_y: 0,
                            count: None,
                        },
                    )),
                    ..Default::default()
                },
                now,
            )?;
            Ok(())
        })
        .unwrap();

    let mut g = Graph::new_single();
    let slot_digest = kura_engine::recipe::ml_slot_digest("subject_mask");
    g.inputs.push(kura_engine::doc::InputSlot {
        id: InputId(1),
        role: kura_engine::doc::InputRole::Fixed { hash: slot_digest },
        decode: DecodeOptions::default(),
    });
    g.nodes.push(Node {
        id: NodeId(1),
        op: "mask.erase".into(),
        v: 1,
        params: json!({ "opacity": 1.0 }),
        inputs: vec![
            PortRef::Input { id: InputId(0) },
            PortRef::Input { id: InputId(1) },
        ],
        seed: 0,
        enabled: true,
        meta: None,
    });
    g.nodes.push(Node {
        id: NodeId(2),
        op: "sprite.split_grid".into(),
        v: 1,
        params: json!({
            "grid": { "cellW": 8, "cellH": 8, "offsetX": 0, "offsetY": 0, "gapX": 0, "gapY": 0 },
            "durationMs": 100,
            "skipEmpty": false
        }),
        inputs: vec![PortRef::Node { id: NodeId(1) }],
        seed: 0,
        enabled: true,
        meta: None,
    });
    g.nodes.push(Node {
        id: NodeId(3),
        op: "sprite.pack_grid".into(),
        v: 1,
        params: json!({ "columns": 1, "gapX": 0, "gapY": 0, "fill": null }),
        inputs: vec![PortRef::Node { id: NodeId(2) }],
        seed: 0,
        enabled: true,
        meta: None,
    });
    g.next_id = 4;
    g.outputs[0].from = PortRef::Node { id: NodeId(3) };
    let recipe = Recipe {
        name: "ML＋グリッド".into(),
        description: String::new(),
        kind: RecipeKind::Each,
        graph: g,
        bindings: vec![Binding {
            node: NodeId(2),
            param: "grid".into(),
            part: None,
            from: Source::Setting {
                key: SettingKey::Grid,
            },
        }],
        ml_inputs: vec![kura_engine::recipe::MlInputSlot {
            slot: "subject_mask".into(),
            generator: "vision.foreground/1".into(),
            params_json: json!({}),
            decode: DecodeOptions::default(),
        }],
        pre_steps: Vec::new(),
    };
    let rec_id = env
        .lib
        .db()
        .write(move |tx| recipes::insert(tx, &recipe, 2))
        .unwrap();

    let p = precheck_of(
        &env,
        RecipeSource::Recipe(rec_id),
        &[edited],
        BatchMode::Overwrite,
        false,
    );
    assert_eq!(p.apply, vec![edited]);

    let job = env.run(rec_id, &[edited], BatchMode::Overwrite);
    assert_done(&job);
    assert_eq!(env_row_state(&env, job.id, edited), "saved");
    assert!(calls.load(Ordering::SeqCst) >= 1);
    assert_consistent(&env.lib);
}
