//! 一括加工とエディタのマスク付き DAG レシピ結合テスト（B19）。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use kura_core::edit::batch::{
    BatchHandler, BatchMode, BatchRequest, DEFAULT_SAVE_AS_NAME, Precheck, PrecheckCx,
    RecipeSource, precheck, start_batch, start_undo,
};
use kura_core::edit::recipes;
use kura_core::edit::save::{Base, EditHandler, SaveAction, SaveRequest, start_save};
use kura_core::edit::{ENGINE_WORK_DIR, EngineFactory, EngineServices, GcHandler, RuntimeConfig};
use kura_core::jobs::{JobKind, JobManager, JobRecord};
use kura_core::library::Library;
use kura_core_test_support::{
    FakeEngineFactory, TestClock, WAIT, add_item, assert_consistent, assert_done, head,
};
use kura_editor_runtime::{self as editor, EditorEnv, OpenRequest, SaveMode, Step, Viewport};
use kura_engine::codec::CodecSet;
use kura_engine::doc::{FormatChoice, InputId, Node, NodeId, PortRef};
use kura_engine::imaging::color::{ColorSpace, standard_icc};
use kura_engine::recipe::{Binding, Recipe, RecipeKind};
use kura_engine::session::{CommitMode, Edit};
use kura_engine::value::{Image, ImageMeta, Palette, PixelFormat, Raster};
use kura_engine::{Graph, NoMonitor, Value};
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
}

struct BatchEnv {
    _dir: tempfile::TempDir,
    lib: Arc<Library>,
    engine: Arc<EngineServices>,
    jobs: Arc<JobManager>,
}

type Row = (i64, String, Option<String>, Option<i64>, Option<i64>);

impl BatchEnv {
    fn new() -> Self {
        Self::build(None, None, true)
    }

    fn with_runtime(budget: Option<u64>, bulk_threads: Option<usize>) -> Self {
        Self::build(budget, bulk_threads, true)
    }

    fn build(budget: Option<u64>, bulk_threads: Option<usize>, start: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let lib = Arc::new(Library::create(&dir.path().join("L")).unwrap());
        let inner = FakeEngineFactory::default();
        let factory = Factory {
            inner,
            budget,
            bulk_threads,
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
        if start {
            jobs.start().unwrap();
        }
        Self {
            _dir: dir,
            lib,
            engine,
            jobs,
        }
    }

    fn recipe(&self, name: &str, graph: &Graph, bindings: Vec<Binding>) -> i64 {
        let recipe = Recipe::new(
            name.into(),
            String::new(),
            RecipeKind::Each,
            graph.clone(),
            bindings,
        )
        .unwrap();
        self.lib
            .db()
            .write(move |tx| recipes::insert(tx, &recipe, 1))
            .unwrap()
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

    fn rows(&self, job: i64) -> Vec<Row> {
        self.lib
            .db()
            .read(move |c| {
                let mut stmt = c.prepare(
                    "SELECT item_id, state, code, version_id, out_item_id FROM batch_items WHERE job_id = ?1 ORDER BY ord",
                )?;
                let rows = stmt.query_map([job], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .unwrap()
    }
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

fn predicted(p: &Precheck) -> BTreeMap<i64, (String, Option<String>)> {
    let mut out = BTreeMap::new();
    for item in &p.apply {
        out.insert(*item, ("適用する".to_string(), None));
    }
    for g in &p.skips {
        for item in &g.items {
            out.insert(*item, (g.state.clone(), Some(g.code.clone())));
        }
    }
    out
}

fn outcomes(env: &BatchEnv, job: i64) -> BTreeMap<i64, (String, Option<String>)> {
    env.rows(job)
        .into_iter()
        .map(|r| {
            let state = match r.1.as_str() {
                "saved" | "unchanged" | "existing" => ("適用する".to_string(), None),
                _ => (r.1, r.2),
            };
            (r.0, state)
        })
        .collect()
}

fn undo_and_wait(env: &BatchEnv, job: i64) -> JobRecord {
    let id = start_undo(env.lib.db(), &env.jobs, &env.engine, job).unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    env.jobs.get(id).unwrap()
}

fn overwrite(env: &BatchEnv, item_id: i64, graph: Graph) {
    let id = start_save(
        env.lib.db(),
        &env.jobs,
        &SaveRequest {
            item_id,
            base: Base {
                hash: head(&env.lib, item_id).hash,
                version: head(&env.lib, item_id).version,
            },
            action: SaveAction::Overwrite { graph },
        },
    )
    .unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_done(&env.jobs.get(id).unwrap());
}

fn decode_pinned(bytes: &[u8], format: &str) -> Value {
    CodecSet::pinned()
        .decode(
            &mut std::io::Cursor::new(bytes),
            format,
            &Default::default(),
            &Default::default(),
            &NoMonitor,
        )
        .unwrap()
        .0
}

fn sheet_value(env: &BatchEnv, item: i64) -> Value {
    let h = head(&env.lib, item);
    let bytes = std::fs::read(env.lib.layout().content_path(&h.hash, &h.ext)).unwrap();
    decode_pinned(&bytes, &h.ext)
}

fn display_p3_icc() -> Vec<u8> {
    standard_icc(ColorSpace::DisplayP3).as_ref().clone()
}

fn gradient_png(w: u32, h: u32, fmt: PixelFormat, bias: [i16; 3], icc: Option<Vec<u8>>) -> Vec<u8> {
    let bpp = fmt.bytes_per_pixel();
    let mut raw = vec![0u8; (w as usize) * (h as usize) * bpp];
    let clamp = |v: i16| v.clamp(0, 255) as u8;
    let palette = (fmt == PixelFormat::Indexed8).then(|| Palette {
        colors: (0..16u8)
            .map(|i| {
                let v = i * 16;
                [
                    clamp(i16::from(v) + bias[0]),
                    clamp(i16::from(v) + bias[1]),
                    clamp(i16::from(255 - v) + bias[2]),
                    if i == 0 { 0 } else { 255 },
                ]
            })
            .collect(),
    });
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) as usize) * bpp;
            let gx = (x * 200 / w.max(1)) as i16 + 20;
            let gy = (y * 180 / h.max(1)) as i16 + 30;
            let r = clamp(gx + bias[0]);
            let g = clamp(((gx + gy) / 2) + bias[1]);
            let b = clamp(gy + bias[2]);
            let a = if (x + y) % 5 == 0 { 160 } else { 255 };
            match fmt {
                PixelFormat::Rgb8 => raw[i..i + 3].copy_from_slice(&[r, g, b]),
                PixelFormat::Rgba8 => raw[i..i + 4].copy_from_slice(&[r, g, b, a]),
                PixelFormat::Rgb16 => {
                    let r16 = (u16::from(r) * 257).to_le_bytes();
                    let g16 = (u16::from(g) * 257).to_le_bytes();
                    let b16 = (u16::from(b) * 257).to_le_bytes();
                    raw[i..i + 2].copy_from_slice(&r16);
                    raw[i + 2..i + 4].copy_from_slice(&g16);
                    raw[i + 4..i + 6].copy_from_slice(&b16);
                }
                PixelFormat::Gray8 => raw[i] = clamp((gx + gy) / 2 + bias[0]),
                PixelFormat::Indexed8 => raw[i] = ((x + y) % 16) as u8,
                other => panic!("想定外の形式 {other:?}"),
            }
        }
    }
    let px = Raster::from_rows(w, h, fmt, palette, &raw).unwrap();
    let value = Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta {
            icc: icc.map(Arc::new),
            ..Default::default()
        },
    }));
    CodecSet::pinned()
        .encode_bytes(&value, "png", &json!({}), &NoMonitor)
        .unwrap()
        .0
}

fn gradient_jpeg(w: u32, h: u32, bias: [i16; 3]) -> Vec<u8> {
    let png = gradient_png(w, h, PixelFormat::Rgb8, bias, None);
    let val = decode_pinned(&png, "png");
    CodecSet::pinned()
        .encode_bytes(&val, "jpeg", &json!({ "quality": 90 }), &NoMonitor)
        .unwrap()
        .0
}

fn editor_save_hash_ext(bytes: &[u8], ext: &str, graph: &Graph) -> [u8; 32] {
    let env = BatchEnv::new();
    let (item, _) = add_item(&env.lib, bytes, ext, "比較");
    let ed = EditorEnv {
        storage: env.lib.editor_storage(),
        jobs: &env.jobs,
        engine: &env.engine,
    };
    let opened = editor::open(
        &ed,
        &OpenRequest {
            item_id: item,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    let out = editor::step(
        &ed,
        &opened.session,
        vec![Step::Commit {
            edit: Edit::Replace {
                graph: graph.clone(),
            },
            mode: CommitMode::Step,
        }],
        &Viewport::whole(),
    )
    .unwrap();
    assert!(out.rejected.is_none(), "{:?}", out.rejected);
    let started = editor::save(&ed, &opened.session, SaveMode::Overwrite, None).unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_done(&env.jobs.get(started.job).unwrap());
    editor::close(ed.engine, &opened.session);
    head(&env.lib, item).hash
}

fn m21_masked_adjust_graph(op: &str, op_params: serde_json::Value) -> Graph {
    let mut g = Graph::new_single();
    g.nodes = vec![
        Node {
            id: NodeId(1),
            op: op.into(),
            v: 1,
            params: op_params,
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 2101,
            enabled: true,
            meta: None,
        },
        Node {
            id: NodeId(2),
            op: "mask.color_range".into(),
            v: 1,
            params: json!({ "color": [140, 120, 100], "tolerance": 85, "softness": 20 }),
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 2102,
            enabled: true,
            meta: None,
        },
        Node {
            id: NodeId(3),
            op: "mask.refine".into(),
            v: 1,
            params: json!({ "morph": 1, "feather": 1.5, "invert": false }),
            inputs: vec![PortRef::Node { id: NodeId(2) }],
            seed: 2103,
            enabled: true,
            meta: None,
        },
        Node {
            id: NodeId(4),
            op: "layer.blend".into(),
            v: 2,
            params: json!({ "mode": "normal", "composite": "over", "opacity": 0.85 }),
            inputs: vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: NodeId(1) },
                PortRef::Node { id: NodeId(3) },
            ],
            seed: 2104,
            enabled: true,
            meta: None,
        },
    ];
    g.outputs[0].from = PortRef::Node { id: NodeId(4) };
    g.next_id = 5;
    g
}

fn m21_mask_fill_graph(color: [u8; 4], opacity: f64, blend: &str, out_fmt: Option<&str>) -> Graph {
    let mut g = Graph::new_single();
    g.nodes = vec![
        Node {
            id: NodeId(1),
            op: "mask.color_range".into(),
            v: 1,
            params: json!({ "color": [140, 120, 100], "tolerance": 80, "softness": 15 }),
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 2111,
            enabled: true,
            meta: None,
        },
        Node {
            id: NodeId(2),
            op: "mask.refine".into(),
            v: 1,
            params: json!({ "morph": 0, "feather": 1.0, "invert": false }),
            inputs: vec![PortRef::Node { id: NodeId(1) }],
            seed: 2112,
            enabled: true,
            meta: None,
        },
        Node {
            id: NodeId(3),
            op: "mask.fill".into(),
            v: 1,
            params: json!({ "color": color, "opacity": opacity, "blend": blend }),
            inputs: vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: NodeId(2) },
            ],
            seed: 2113,
            enabled: true,
            meta: None,
        },
    ];
    g.outputs[0].from = PortRef::Node { id: NodeId(3) };
    if let Some(fmt) = out_fmt {
        g.outputs[0].format = FormatChoice::To {
            format: fmt.into(),
            options: json!({}),
        };
    }
    g.next_id = 4;
    g
}

fn m21_mask_erase_graph(opacity: f64, out_fmt: Option<&str>) -> Graph {
    let mut g = Graph::new_single();
    g.nodes = vec![
        Node {
            id: NodeId(1),
            op: "mask.color_range".into(),
            v: 1,
            params: json!({ "color": [140, 120, 100], "tolerance": 85, "softness": 10 }),
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 2121,
            enabled: true,
            meta: None,
        },
        Node {
            id: NodeId(2),
            op: "mask.erase".into(),
            v: 1,
            params: json!({ "opacity": opacity }),
            inputs: vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: NodeId(1) },
            ],
            seed: 2122,
            enabled: true,
            meta: None,
        },
    ];
    g.outputs[0].from = PortRef::Node { id: NodeId(2) };
    if let Some(fmt) = out_fmt {
        g.outputs[0].format = FormatChoice::To {
            format: fmt.into(),
            options: json!({}),
        };
    }
    g.next_id = 3;
    g
}

/// B19（M21 段 3）：マスク付き DAG レシピの一括適用とエディタ保存の E4 バイト完全一致。
#[test]
fn b19_m21_mask_recipes_match_editor_e4() {
    let env = BatchEnv::new();
    let p3 = display_p3_icc();
    assert!(kura_engine::imaging::icc::is_display_p3(&p3));

    let sources: Vec<(&str, &str, Vec<u8>)> = vec![
        ("jpg_rgb8", "jpg", gradient_jpeg(64, 48, [10, -5, -15])),
        (
            "png_rgba8",
            "png",
            gradient_png(48, 64, PixelFormat::Rgba8, [0, 0, 0], None),
        ),
        (
            "png_gray8",
            "png",
            gradient_png(40, 32, PixelFormat::Gray8, [0, 0, 0], None),
        ),
        (
            "png_rgb16",
            "png",
            gradient_png(56, 40, PixelFormat::Rgb16, [-8, 6, 12], None),
        ),
        (
            "png_p3",
            "png",
            gradient_png(72, 48, PixelFormat::Rgb8, [8, -4, 4], Some(p3.clone())),
        ),
    ];
    type MaskSample<'a> = (i64, [u8; 32], &'a str, &'a str, &'a [u8]);
    let items: Vec<MaskSample<'_>> = sources
        .iter()
        .map(|(name, ext, bytes)| {
            let (id, orig_hash) = add_item(&env.lib, bytes, ext, name);
            (id, orig_hash, *name, *ext, bytes.as_slice())
        })
        .collect();
    let ids: Vec<i64> = items.iter().map(|i| i.0).collect();

    let mut editor_doc = m21_masked_adjust_graph("adjust.exposure", json!({ "ev": 0.65 }));
    editor_doc.nodes.push(Node {
        id: NodeId(5),
        op: "image.blank".into(),
        v: 1,
        params: json!({ "width": 64, "height": 48, "format": "rgba8" }),
        inputs: Vec::new(),
        seed: 5,
        enabled: true,
        meta: None,
    });
    editor_doc.nodes.push(Node {
        id: NodeId(6),
        op: "layer.blend".into(),
        v: 2,
        params: json!({ "mode": "normal", "composite": "over", "opacity": 0.5 }),
        inputs: vec![
            PortRef::Node { id: NodeId(4) },
            PortRef::Node { id: NodeId(5) },
        ],
        seed: 6,
        enabled: true,
        meta: None,
    });
    editor_doc.outputs[0].from = PortRef::Node { id: NodeId(6) };
    editor_doc.next_id = 7;

    let rt = env.engine.runtime().unwrap().clone();
    let keep = [NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5)];
    let rec_adj = recipes::create_from_editor(
        env.lib.db(),
        &rt,
        "M21 マスク調整",
        "色域＋整え＋露出",
        recipes::EditorPick {
            graph: &editor_doc,
            keep: &keep,
            with_format: false,
            bindings: Vec::new(),
            pre_steps: Vec::new(),
        },
    )
    .unwrap();
    let list_rows = env.lib.db().read(recipes::list).unwrap();
    let summary = list_rows.iter().find(|r| r.id == rec_adj).unwrap();
    assert_eq!(summary.nodes, 4);
    assert_eq!(
        summary.ops,
        vec![
            "adjust.exposure",
            "mask.color_range",
            "mask.refine",
            "layer.blend"
        ]
    );
    let exported = recipes::export(env.lib.db(), &rt, rec_adj).unwrap();
    let (reimported, notes) = recipes::import(env.lib.db(), &rt, &exported).unwrap();
    assert!(notes.is_empty());
    assert_eq!(
        recipes::get(env.lib.db(), &rt, rec_adj).unwrap().recipe,
        recipes::get(env.lib.db(), &rt, reimported).unwrap().recipe
    );

    let graph_adj = m21_masked_adjust_graph("adjust.exposure", json!({ "ev": 0.65 }));
    let pre_adj = precheck_of(
        &env,
        RecipeSource::Recipe(rec_adj),
        &ids,
        BatchMode::Overwrite,
        false,
    );
    assert_eq!(pre_adj.apply, ids);
    assert!(pre_adj.skips.is_empty(), "{pre_adj:#?}");
    let job_adj = env.run(rec_adj, &ids, BatchMode::Overwrite);
    assert_done(&job_adj);
    assert_eq!(outcomes(&env, job_adj.id), predicted(&pre_adj));
    for &(id, orig_hash, name, ext, bytes) in &items {
        let batch_hash = head(&env.lib, id).hash;
        assert_ne!(batch_hash, orig_hash, "{name}: 変化していません");
        assert_eq!(batch_hash, editor_save_hash_ext(bytes, ext, &graph_adj));
    }
    let Value::Image(p3_out) = sheet_value(&env, items[4].0) else {
        panic!("画像ではありません")
    };
    assert_eq!(p3_out.meta.icc.as_deref(), Some(&p3));

    assert_done(&undo_and_wait(&env, job_adj.id));
    for &(id, orig_hash, name, _, _) in &items {
        assert_eq!(head(&env.lib, id).hash, orig_hash, "{name}: Undo 不一致");
    }

    let graph_fill = m21_mask_fill_graph([220, 60, 40, 200], 0.85, "over", None);
    let rec_fill = env.recipe("M21 マスク塗り", &graph_fill, Vec::new());
    let job_fill = env.run(rec_fill, &ids, BatchMode::Overwrite);
    assert_done(&job_fill);
    for &(id, orig_hash, name, ext, bytes) in &items {
        let batch_hash = head(&env.lib, id).hash;
        assert_ne!(batch_hash, orig_hash, "{name}: mask.fill で変化なし");
        assert_eq!(batch_hash, editor_save_hash_ext(bytes, ext, &graph_fill));
    }
    assert_done(&undo_and_wait(&env, job_fill.id));

    let graph_erase = m21_mask_erase_graph(0.9, Some("png"));
    let rec_erase = env.recipe("M21 マスク消し", &graph_erase, Vec::new());
    let save_as = BatchMode::SaveAs {
        name: DEFAULT_SAVE_AS_NAME.into(),
    };
    let job_erase = env.run(rec_erase, &ids, save_as);
    assert_done(&job_erase);
    for (row, &(_, orig_hash, name, ext, bytes)) in env.rows(job_erase.id).iter().zip(&items) {
        assert_eq!(row.1, "saved", "{name}: {row:?}");
        assert_eq!(head(&env.lib, row.0).hash, orig_hash);
        let out_id = row.4.unwrap();
        assert_eq!(
            head(&env.lib, out_id).hash,
            editor_save_hash_ext(bytes, ext, &graph_erase)
        );
    }

    let pre_masked = m21_masked_adjust_graph("adjust.tone", json!({ "contrast": 20.0 }));
    overwrite(&env, items[1].0, pre_masked.clone());
    let pre_comp = precheck_of(
        &env,
        RecipeSource::Recipe(rec_adj),
        &[items[1].0],
        BatchMode::Overwrite,
        false,
    );
    assert_eq!(pre_comp.composed, vec![items[1].0]);
    assert_done(&env.run(rec_adj, &[items[1].0], BatchMode::Overwrite));
    let combined = kura_engine::doc::compose(&pre_masked, &graph_adj).unwrap();
    assert_eq!(
        head(&env.lib, items[1].0).hash,
        editor_save_hash_ext(items[1].4, items[1].3, &combined)
    );

    let env_1t = BatchEnv::with_runtime(None, Some(1));
    let env_4t = BatchEnv::with_runtime(None, Some(4));
    let (id_1t, _) = add_item(&env_1t.lib, items[1].4, "png", "1t");
    let (id_4t, _) = add_item(&env_4t.lib, items[1].4, "png", "4t");
    let r_1t = env_1t.recipe("adj", &graph_adj, Vec::new());
    let r_4t = env_4t.recipe("adj", &graph_adj, Vec::new());
    assert_done(&env_1t.run(r_1t, &[id_1t], BatchMode::Overwrite));
    assert_done(&env_4t.run(r_4t, &[id_4t], BatchMode::Overwrite));
    assert_eq!(head(&env_1t.lib, id_1t).hash, head(&env_4t.lib, id_4t).hash);
    assert_consistent(&env.lib);
    assert_consistent(&env_1t.lib);
    assert_consistent(&env_4t.lib);
}
