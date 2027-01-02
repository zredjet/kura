//! 一括加工とエディタの結合テスト（B12 / B18 / B19 / M32a ML 連携）。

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
use kura_core::jobs::{JobKind, JobManager, JobRecord, JobState};
use kura_core::library::Library;
use kura_core_test_support::{
    FakeEngineFactory, TestClock, WAIT, add_item, assert_consistent, assert_done, doc, flip, head,
};
use kura_editor_runtime::{
    self as editor, EditorEnv, EditorError, OpenRequest, SaveMode, Step, Viewport,
};
use kura_engine::analysis::AnalysisOutput as _;
use kura_engine::analysis::image::histogram::HistogramOutput;
use kura_engine::codec::CodecSet;
use kura_engine::imaging::color::{ColorSpace, standard_icc};
use kura_engine::ops::adjust::auto_levels::auto_levels_params;
use kura_engine::ops::adjust::auto_white_balance::auto_white_balance_params;
use kura_engine::recipe::{Binding, Recipe, RecipeKind};
use kura_engine::session::{CommitMode, Edit};
use kura_engine::value::{Image, ImageMeta, Palette, PixelFormat, Raster};
use kura_engine::{Graph, NoMonitor, Value};
use serde_json::json;

struct Factory {
    inner: FakeEngineFactory,
    budget: Option<u64>,
    bulk_threads: Option<usize>,
    gate: Option<Arc<PauseGate>>,
}

struct PauseGate {
    calls: std::sync::atomic::AtomicUsize,
    entered: std::sync::mpsc::SyncSender<()>,
    release: (std::sync::Mutex<bool>, std::sync::Condvar),
}

struct GatedPngEncoder {
    inner: Arc<dyn kura_engine::codec::Encoder>,
    gate: Arc<PauseGate>,
}

impl kura_engine::codec::Encoder for GatedPngEncoder {
    fn id(&self) -> &'static str {
        self.inner.id()
    }
    fn tier(&self) -> kura_engine::codec::Tier {
        self.inner.tier()
    }
    fn can_encode(&self, format: &str, shape: &kura_engine::Shape) -> bool {
        self.inner.can_encode(format, shape)
    }
    fn options(&self, format: &str) -> kura_engine::op::ParamSchema {
        self.inner.options(format)
    }
    fn caps(&self, format: &str, opts: &serde_json::Value) -> kura_engine::codec::MetaCaps {
        self.inner.caps(format, opts)
    }
    fn work_bytes(
        &self,
        format: &str,
        shape: &kura_engine::Shape,
        opts: &serde_json::Value,
    ) -> u64 {
        self.inner.work_bytes(format, shape, opts)
    }
    fn encode(
        &self,
        value: &Value,
        format: &str,
        opts: &serde_json::Value,
        out: &mut dyn std::io::Write,
        mon: &dyn kura_engine::Monitor,
    ) -> Result<u64, kura_engine::EngineError> {
        // 1 件目は即通過させ、2 件目で一時停止要求を確実に受けるためゲートで待つ
        let n = self
            .gate
            .calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if n == 1 {
            let _ = self.gate.entered.try_send(());
            let (lock, cv) = &self.gate.release;
            let mut ready = lock.lock().unwrap();
            while !*ready {
                ready = cv.wait(ready).unwrap();
            }
        }
        self.inner.encode(value, format, opts, out, mon)
    }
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
        let Some(gate) = &self.gate else {
            return self.inner.codecs(work_dir);
        };
        let pinned = CodecSet::pinned();
        let mut set = CodecSet::default();
        let probe = kura_engine::Shape::Image {
            w: kura_engine::Dim::Exact(1),
            h: kura_engine::Dim::Exact(1),
            fmt: PixelFormat::Rgba8,
        };
        set.add_decoder(pinned.decoders_for("png")[0].clone())
            .unwrap();
        set.add_encoder(Arc::new(GatedPngEncoder {
            inner: pinned.encoder("png", &probe).unwrap().clone(),
            gate: Arc::clone(gate),
        }))
        .unwrap();
        set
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
        Self::build(None, None, None, true)
    }

    fn with_runtime(budget: Option<u64>, bulk_threads: Option<usize>) -> Self {
        Self::build(budget, bulk_threads, None, true)
    }

    fn with_pause_gate(gate: Arc<PauseGate>) -> Self {
        Self::build(None, Some(1), Some(gate), true)
    }

    fn build(
        budget: Option<u64>,
        bulk_threads: Option<usize>,
        gate: Option<Arc<PauseGate>>,
        start: bool,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let lib = Arc::new(Library::create(&dir.path().join("L")).unwrap());
        let inner = FakeEngineFactory::default();
        let factory = Factory {
            inner,
            budget,
            bulk_threads,
            gate,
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

    fn png(&self, seed: u64) -> (i64, Vec<u8>) {
        let bytes = kura_core_test_support::sprite(seed);
        let (id, _) = add_item(&self.lib, &bytes, "png", &format!("絵{seed}"));
        (id, bytes)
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

fn m19_recipe_a() -> Graph {
    let mut g = Graph::new_single();
    for (op, params, seed) in [
        (
            "adjust.auto_levels",
            json!({ "clip": 0.5, "perChannel": false }),
            0u64,
        ),
        ("adjust.auto_white_balance", json!({ "amount": 75 }), 0),
        ("adjust.exposure", json!({ "ev": 0.35 }), 0),
        (
            "adjust.tone",
            json!({ "brightness": 6, "contrast": 14, "highlights": -12, "shadows": 18, "whites": 5, "blacks": -5 }),
            0,
        ),
        (
            "adjust.levels",
            json!({ "master": { "inBlack": 0.02, "inWhite": 0.96, "gamma": 1.08, "outBlack": 0.0, "outWhite": 1.0 } }),
            0,
        ),
        (
            "adjust.curves",
            json!({ "master": [[0.0, 0.0], [0.25, 0.21], [0.75, 0.80], [1.0, 1.0]] }),
            0,
        ),
        (
            "adjust.hsl",
            json!({ "mode": "adjust", "hue": 6, "saturation": 12, "lightness": 3 }),
            0,
        ),
        (
            "adjust.vibrance",
            json!({ "vibrance": 16, "saturation": 5 }),
            0,
        ),
        (
            "adjust.white_balance",
            json!({ "temperature": 10, "tint": -4 }),
            0,
        ),
        (
            "adjust.color_balance",
            json!({ "midtonesCyanRed": 8, "highlightsYellowBlue": -6, "preserveLuminosity": true }),
            0,
        ),
        (
            "adjust.channel_mixer",
            json!({ "mode": "color", "red": { "r": 102, "g": -2, "b": 0, "constant": 0 } }),
            0,
        ),
        (
            "image.rotate",
            json!({ "angle": 7.5, "canvas": "crop", "filter": "lanczos3" }),
            0,
        ),
        ("filter.gaussian_blur", json!({ "radius": 1.8 }), 0),
        (
            "filter.unsharp_mask",
            json!({ "amount": 70, "radius": 1.2, "threshold": 3 }),
            0,
        ),
        (
            "filter.vignette",
            json!({ "amount": -20, "midpoint": 50, "roundness": 0, "feather": 50 }),
            0,
        ),
        (
            "filter.noise",
            json!({ "amount": 12, "monochrome": false }),
            1908,
        ),
    ] {
        g.push_linear(op, 1, params, seed).unwrap();
    }
    g
}

fn m19_recipe_b() -> Graph {
    let mut g = Graph::new_single();
    g.push_linear("adjust.posterize", 1, json!({ "levels": 10 }), 0)
        .unwrap();
    g.push_linear("adjust.threshold", 1, json!({ "level": 128 }), 0)
        .unwrap();
    g.push_linear("adjust.invert", 1, json!({}), 0).unwrap();
    g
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

fn editor_save_hash(bytes: &[u8], graph: &Graph) -> [u8; 32] {
    editor_save_hash_ext(bytes, "png", graph)
}

/// B12：複数件を実行中の一括ジョブを途中（一部コミット済み・残り pending）で一時停止した状態でも、
/// 未処理アイテムをエディタで開こうとすると `SavePending` を返して排他する。
#[test]
fn b12_paused_batch_refuses_editor_open_with_save_pending() {
    let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
    let gate = Arc::new(PauseGate {
        calls: std::sync::atomic::AtomicUsize::new(0),
        entered: tx,
        release: (std::sync::Mutex::new(false), std::sync::Condvar::new()),
    });
    let env = BatchEnv::with_pause_gate(Arc::clone(&gate));
    let g = doc(&[flip("vertical")], None);
    let recipe = env.recipe("反転", &g, Vec::new());
    let (item1, _) = env.png(1);
    let (item2, _) = env.png(2);
    let (item3, _) = env.png(3);
    let job = env.start(recipe, &[item1, item2, item3], BatchMode::Overwrite, false);

    // 1 件目が保存完了し、2 件目のエンコードで待機するまで待つ
    rx.recv_timeout(WAIT)
        .expect("2 件目のエンコードに到達しませんでした");
    let deadline = std::time::Instant::now() + WAIT;
    while env.rows(job).iter().all(|r| r.1 != "saved") {
        assert!(
            std::time::Instant::now() < deadline,
            "1 件目が saved になりません"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    // 実行中に一時停止を要求し、2 件目のゲートを解放して Paused 状態へ遷移させる
    env.jobs.pause(job).unwrap();
    {
        let (lock, cv) = &gate.release;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    let deadline = std::time::Instant::now() + WAIT;
    while env.jobs.get(job).unwrap().state != JobState::Paused {
        assert!(
            std::time::Instant::now() < deadline,
            "ジョブが Paused になりません: {:?}",
            env.jobs.get(job).unwrap().state
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    let rows = env.rows(job);
    assert!(
        rows.iter().any(|r| r.1 == "saved"),
        "一部コミット済みであること: {rows:?}"
    );
    let pending_item = rows
        .iter()
        .find(|r| r.1 == "pending")
        .map(|r| r.0)
        .unwrap_or_else(|| panic!("未処理（pending）アイテムが残っていません: {rows:?}"));

    let opened = editor::open(
        &EditorEnv {
            storage: env.lib.editor_storage(),
            jobs: &env.jobs,
            engine: &env.engine,
        },
        &OpenRequest {
            item_id: pending_item,
            viewport: Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    );
    assert!(
        matches!(opened, Err(EditorError::SavePending { job: j }) if j == job),
        "{:?}",
        opened.err()
    );
    assert!(env.engine.current_editor().is_none());
    env.jobs.cancel(job).unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_consistent(&env.lib);
}

/// B18（M19 段 8）：M19 全 19 操作レシピの一括適用とエディタ保存の E4 バイト完全一致。
#[test]
fn b18_m19_image_recipes_match_editor_e4() {
    let env = BatchEnv::new();
    let p3 = display_p3_icc();
    assert!(kura_engine::imaging::icc::is_display_p3(&p3));

    let sources: Vec<(&str, Vec<u8>)> = vec![
        (
            "rgb_warm",
            gradient_png(48, 36, PixelFormat::Rgb8, [-35, -45, -75], None),
        ),
        (
            "rgb_cool",
            gradient_png(48, 36, PixelFormat::Rgb8, [10, 25, 55], None),
        ),
        (
            "rgba",
            gradient_png(48, 36, PixelFormat::Rgba8, [0, 0, 0], None),
        ),
        (
            "gray",
            gradient_png(48, 36, PixelFormat::Gray8, [-10, 0, 0], None),
        ),
        (
            "indexed",
            gradient_png(48, 36, PixelFormat::Indexed8, [5, -5, 10], None),
        ),
        (
            "p3",
            gradient_png(48, 36, PixelFormat::Rgb8, [12, -8, 4], Some(p3.clone())),
        ),
        (
            "rgb16",
            gradient_png(48, 36, PixelFormat::Rgb16, [-12, 8, 18], None),
        ),
    ];
    let items: Vec<(i64, [u8; 32], &str, &[u8])> = sources
        .iter()
        .map(|(name, bytes)| {
            let (id, orig_hash) = add_item(&env.lib, bytes, "png", name);
            (id, orig_hash, *name, bytes.as_slice())
        })
        .collect();
    let ids: Vec<i64> = items.iter().map(|i| i.0).collect();

    let graph_a = m19_recipe_a();
    let recipe_a = env.recipe("M19 総合", &graph_a, Vec::new());
    let pre = precheck_of(
        &env,
        RecipeSource::Recipe(recipe_a),
        &ids,
        BatchMode::Overwrite,
        false,
    );
    assert_eq!(pre.apply, ids);
    assert!(pre.skips.is_empty(), "{pre:#?}");
    let rec_a = env.run(recipe_a, &ids, BatchMode::Overwrite);
    assert_done(&rec_a);
    assert_eq!(outcomes(&env, rec_a.id), predicted(&pre));
    for (id, orig_hash, name, bytes) in &items {
        let batch_hash = head(&env.lib, *id).hash;
        assert_ne!(batch_hash, *orig_hash, "{name}: 変化していません");
        assert_eq!(
            batch_hash,
            editor_save_hash(bytes, &graph_a),
            "{name}: E4 違反"
        );
    }
    let Value::Image(p3_out) = sheet_value(&env, items[5].0) else {
        panic!("画像ではありません")
    };
    assert_eq!(p3_out.meta.icc.as_deref(), Some(&p3));

    assert_done(&undo_and_wait(&env, rec_a.id));
    for (id, orig_hash, name, _) in &items {
        assert_eq!(head(&env.lib, *id).hash, *orig_hash, "{name}: Undo 不一致");
    }

    let graph_b = m19_recipe_b();
    let recipe_b = env.recipe("M19 グラフィック", &graph_b, Vec::new());
    let save_as = BatchMode::SaveAs {
        name: DEFAULT_SAVE_AS_NAME.into(),
    };
    let rec_b = env.run(recipe_b, &[items[2].0, items[3].0], save_as);
    assert_done(&rec_b);
    for (row, &(_, orig_hash, name, bytes)) in env.rows(rec_b.id).iter().zip(&[items[2], items[3]])
    {
        assert_eq!(row.1, "saved", "{name}: {row:?}");
        assert_eq!(head(&env.lib, row.0).hash, orig_hash);
        let out_id = row.4.unwrap();
        assert_eq!(
            head(&env.lib, out_id).hash,
            editor_save_hash(bytes, &graph_b)
        );
    }

    let mut pre_edit = Graph::new_single();
    pre_edit
        .push_linear("adjust.exposure", 1, json!({ "ev": 0.5 }), 0)
        .unwrap();
    overwrite(&env, items[0].0, pre_edit.clone());
    let pre_comp = precheck_of(
        &env,
        RecipeSource::Recipe(recipe_b),
        &[items[0].0],
        BatchMode::Overwrite,
        false,
    );
    assert_eq!(pre_comp.composed, vec![items[0].0]);
    assert_done(&env.run(recipe_b, &[items[0].0], BatchMode::Overwrite));
    let combined = kura_engine::doc::compose(&pre_edit, &graph_b).unwrap();
    assert_eq!(
        head(&env.lib, items[0].0).hash,
        editor_save_hash(items[0].3, &combined)
    );

    let engine = kura_engine::Engine::new().unwrap();
    let hist_of = |bytes: &[u8]| {
        let v = decode_pinned(bytes, "png");
        let req = kura_engine::analysis::AnalysisRequest {
            id: "image.histogram".into(),
            v: None,
            params: json!({}),
        };
        let res = engine.analyze_dyn(&req, &v, &NoMonitor).unwrap();
        HistogramOutput::from_canonical(&res.output).unwrap()
    };
    let warm_h = hist_of(items[0].3);
    let cool_h = hist_of(items[1].3);
    let warm_lvl = auto_levels_params(&warm_h, 0.5, false);
    let cool_lvl = auto_levels_params(&cool_h, 0.5, false);
    assert_ne!(warm_lvl, cool_lvl);
    assert_ne!(
        auto_white_balance_params(&warm_h, 100.0),
        auto_white_balance_params(&cool_h, 100.0)
    );
    let auto_env = BatchEnv::new();
    let (w_item, _) = add_item(&auto_env.lib, items[0].3, "png", "auto暖");
    let (c_item, _) = add_item(&auto_env.lib, items[1].3, "png", "auto寒");
    let auto_graph = doc(
        &[
            (
                "adjust.auto_levels",
                json!({ "clip": 0.5, "perChannel": false }),
            ),
            ("adjust.auto_white_balance", json!({ "amount": 100 })),
        ],
        None,
    );
    let auto_rec = auto_env.recipe("自動補正", &auto_graph, Vec::new());
    assert_done(&auto_env.run(auto_rec, &[w_item, c_item], BatchMode::Overwrite));
    assert_eq!(
        head(&auto_env.lib, w_item).hash,
        editor_save_hash(items[0].3, &auto_graph)
    );
    assert_eq!(
        head(&auto_env.lib, c_item).hash,
        editor_save_hash(items[1].3, &auto_graph)
    );
    assert_consistent(&auto_env.lib);
    let warm_static = doc(
        &[("adjust.levels", serde_json::to_value(&warm_lvl).unwrap())],
        None,
    );
    let cool_auto_lvl = doc(
        &[(
            "adjust.auto_levels",
            json!({ "clip": 0.5, "perChannel": false }),
        )],
        None,
    );
    assert_ne!(
        editor_save_hash(items[1].3, &warm_static),
        editor_save_hash(items[1].3, &cool_auto_lvl)
    );

    let env_1t = BatchEnv::with_runtime(None, Some(1));
    let env_4t = BatchEnv::with_runtime(None, Some(4));
    let (id_1t, _) = add_item(&env_1t.lib, items[0].3, "png", "1t");
    let (id_4t, _) = add_item(&env_4t.lib, items[0].3, "png", "4t");
    let r_1t = env_1t.recipe("A", &graph_a, Vec::new());
    let r_4t = env_4t.recipe("A", &graph_a, Vec::new());
    assert_done(&env_1t.run(r_1t, &[id_1t], BatchMode::Overwrite));
    assert_done(&env_4t.run(r_4t, &[id_4t], BatchMode::Overwrite));
    assert_eq!(head(&env_1t.lib, id_1t).hash, head(&env_4t.lib, id_4t).hash);
    assert_consistent(&env.lib);
    assert_consistent(&env_1t.lib);
    assert_consistent(&env_4t.lib);
}
