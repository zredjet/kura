//! 一括加工のジョブの試験（M14 段 4。docs/editing.md §14「一括加工の受け入れテスト」の B1〜）。固定の段のコーデック（とダミーの
//! Platform のデコーダ）とダミーのエンジンの部品で、Linux でも回る。耐久は数えるダミー（ファイルの同期は `sync_all`）で、区切りの
//! 同期の回数を見る。どの試験も終わりに整合性・予告・staging・バージョンの不変条件を確認する。

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use kura_engine::codec::{CodecEnv, Decoder, ReadSeek, Tier};
use kura_engine::doc::{DecodeOptions, FormatChoice, InputId, NodeId};
use kura_engine::recipe::{Binding, Facts, SettingKey, Source, TimeAnchor, bound_json};
use kura_engine::testgen::InputGen;
use kura_engine::value::PixelFormat;
use kura_engine::{Digest, EngineError, Graph, Limits, Monitor, NoMonitor, Shape, Value};
use kura_test_support::testing::platform::FakePlatformDecoder;
use rusqlite::params;
use serde_json::{Value as Json, json};

use super::GcHandler;
use super::batch::precheck::{Loss, OutputGroup, ShapeInfo};
use super::batch::{
    BatchAction, BatchHandler, BatchMode, BatchRequest, Precheck, PrecheckCx, RecipeSource,
    pending_batch, precheck, start_batch, start_undo,
};
use super::recipes::{self, EditorPick};
use super::save::{EditHandler, Fault};
use super::save_stream_tests::{
    add_audio, audio_doc, decode_pinned, dyn_doc, eq_doc, noise_file, whole_path,
};
use super::save_tests::{
    DAY, TestClock, WAIT, add_item, assert_consistent, count, doc, flip, hash_of, head,
    heic_codecs, heic_decoder, render_png, sink, sprite, versions_of,
};
use super::services::fake::FakeEngineFactory;
use super::services::{Durability, EngineFactory};
use super::{CodecSet, ENGINE_WORK_DIR, EngineServices};
use crate::edit::runtime::RuntimeConfig;
use crate::jobs::{
    JobContext, JobEnd, JobEvent, JobHandler, JobKind, JobManager, JobRecord, JobState,
};
use crate::library::{Library, LibrarySession, Services};
use crate::media::fake::FakeBackend;

/// コミットの直前の割り込み（ライブラリ・エンジンの部品・アイテムの ID）。
type CommitHook = Arc<dyn Fn(&Library, &Arc<EngineServices>, i64) + Send + Sync>;

/// コミットの直前の割り込み（ジョブの管理・ライブラリ・アイテムの ID。動いている一括を止める・保存を投入する）。
type JobsHook = Arc<dyn Fn(&JobManager, &Library, i64) + Send + Sync>;

/// 準備の途中（スキップする規則を見たあと）の割り込み（ライブラリ・アイテムの ID）。
type PrepareHook = Arc<dyn Fn(&Library, i64) + Send + Sync>;

/// 試験の割り込みと差し替え。
#[derive(Default)]
struct Hooks {
    commit: Option<CommitHook>,
    jobs: Option<JobsHook>,
    prepare: Option<PrepareHook>,
    /// 保存のジョブの処理の差し替え（譲る試験）。
    edit: Option<Arc<dyn JobHandler>>,
    /// 一括の 1 件ずつの保存の段ごとの割り込み（作り直しの途中で止める）。
    save: Option<super::save::Hook>,
    /// 強制終了（`crash`）を、構えたあとだけ効かせる。
    crash_armed: Option<Arc<AtomicBool>>,
}

/// 対象の行（item, state, code, version_id, out_item_id）。
type Row = (i64, String, Option<String>, Option<i64>, Option<i64>);

/// 数える耐久（ファイルの同期は本物の `sync_all`、区切りは数えるだけ）。
#[derive(Default)]
struct Counting {
    files: AtomicUsize,
    barriers: AtomicUsize,
    fail_barrier: AtomicBool,
    /// コミットするたびの、それまでの区切りの同期の回数。
    at_commit: Mutex<Vec<usize>>,
}

impl Durability for Counting {
    fn sync_file(&self, file: &std::fs::File) -> std::io::Result<()> {
        self.files.fetch_add(1, Ordering::SeqCst);
        file.sync_all()
    }

    fn barrier(&self, _file: &std::fs::File) -> std::io::Result<()> {
        self.barriers.fetch_add(1, Ordering::SeqCst);
        if self.fail_barrier.load(Ordering::SeqCst) {
            return Err(std::io::Error::other("injected barrier failure"));
        }
        Ok(())
    }
}

/// ダミーのエンジンの部品に、数える耐久を付けたもの。
struct Factory {
    inner: FakeEngineFactory,
    durability: Arc<Counting>,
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

    fn durability(&self) -> Arc<dyn Durability> {
        self.durability.clone()
    }

    fn ml_mask_provider(&self) -> Option<Arc<dyn crate::ml_worker::MlMaskProvider>> {
        self.inner.ml_mask_provider()
    }
}

/// 一括と保存のジョブだけを動かすライブラリ。
struct BatchEnv {
    dir: tempfile::TempDir,
    lib: Arc<Library>,
    engine: Arc<EngineServices>,
    jobs: Arc<JobManager>,
    durability: Arc<Counting>,
    codecs: Option<Arc<Mutex<CodecSet>>>,
    /// GC の時計（[`BatchEnv::gc`] が 8 日進める）。
    clock: TestClock,
}

impl BatchEnv {
    fn new() -> Self {
        Self::with(None, None, true)
    }

    /// `codecs`（なければ固定の段）、`crash`（n 件コミットしたあとの次のコミットを落とす）、`start`（ジョブを動かすか）。
    fn with(
        codecs: Option<Arc<Mutex<CodecSet>>>,
        crash: Option<(usize, Fault)>,
        start: bool,
    ) -> Self {
        Self::build(codecs, crash, start, Hooks::default())
    }

    /// コミットの直前の割り込み `hook`（ライブラリ・エンジンの部品・アイテムの ID を受け取る）つき。
    fn with_hook(hook: CommitHook) -> Self {
        Self::build(
            None,
            None,
            true,
            Hooks {
                commit: Some(hook),
                ..Hooks::default()
            },
        )
    }

    /// コミットの直前の、ジョブの管理を受け取る割り込みつき。
    fn with_jobs_hook(hook: JobsHook) -> Self {
        Self::build(
            None,
            None,
            true,
            Hooks {
                jobs: Some(hook),
                ..Hooks::default()
            },
        )
    }

    /// メモリ予算と一括スレッド数を指定した場（M19 段 8 の事前チェック・決定性の検証）。
    fn with_runtime(budget: Option<u64>, bulk_threads: Option<usize>) -> Self {
        Self::build_with_runtime(
            None,
            None,
            true,
            Hooks::default(),
            budget,
            bulk_threads,
            None,
        )
    }

    /// テスト用 ML マスクプロバイダ付きの場（M32a）。
    fn with_ml(
        provider: Arc<dyn crate::ml_worker::MlMaskProvider>,
        hooks: Hooks,
        budget: Option<u64>,
    ) -> Self {
        Self::build_with_runtime(None, None, true, hooks, budget, Some(1), Some(provider))
    }

    fn build(
        codecs: Option<Arc<Mutex<CodecSet>>>,
        crash: Option<(usize, Fault)>,
        start: bool,
        hooks: Hooks,
    ) -> Self {
        Self::build_with_runtime(codecs, crash, start, hooks, None, None, None)
    }

    fn build_with_runtime(
        codecs: Option<Arc<Mutex<CodecSet>>>,
        crash: Option<(usize, Fault)>,
        start: bool,
        hooks: Hooks,
        budget: Option<u64>,
        bulk_threads: Option<usize>,
        ml_provider: Option<Arc<dyn crate::ml_worker::MlMaskProvider>>,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let lib = Arc::new(Library::create(&dir.path().join("L")).unwrap());
        let durability = Arc::new(Counting::default());
        let mut inner = match &codecs {
            Some(set) => FakeEngineFactory::with_codecs(set.clone()),
            None => FakeEngineFactory::default(),
        };
        if let Some(provider) = ml_provider {
            inner = inner.with_ml_provider(provider);
        }
        let factory = Factory {
            inner,
            durability: durability.clone(),
            budget,
            bulk_threads,
        };
        let engine = Arc::new(EngineServices::new(
            Arc::new(factory),
            lib.layout().staging_dir().join(ENGINE_WORK_DIR),
        ));
        let mut batch = BatchHandler::new(engine.clone());
        if let Some(hook) = hooks.save {
            batch = batch.with_save_hook(hook);
        }
        batch.crash = crash;
        batch.crash_armed = hooks.crash_armed;
        let slot: Arc<OnceLock<Weak<JobManager>>> = Arc::default();
        {
            let (lib, engine, durability, slot) = (
                lib.clone(),
                engine.clone(),
                durability.clone(),
                slot.clone(),
            );
            let (commit, on_jobs) = (hooks.commit, hooks.jobs);
            batch.before_commit = Some(Arc::new(move |item| {
                let barriers = durability.barriers.load(Ordering::SeqCst);
                durability.at_commit.lock().unwrap().push(barriers);
                if let Some(hook) = &commit {
                    hook(&lib, &engine, item);
                }
                if let Some(hook) = &on_jobs
                    && let Some(jobs) = slot.get().and_then(Weak::upgrade)
                {
                    hook(&jobs, &lib, item);
                }
            }));
        }
        if let Some(hook) = hooks.prepare {
            let lib = lib.clone();
            batch.before_prepare = Some(Arc::new(move |item| hook(&lib, item)));
        }
        let edit: Arc<dyn JobHandler> = match hooks.edit {
            Some(h) => h,
            None => Arc::new(EditHandler::new(engine.clone())),
        };
        let events: Arc<Mutex<Vec<JobEvent>>> = Arc::default();
        let clock = TestClock::default();
        let jobs = Arc::new(
            JobManager::new(
                lib.clone(),
                vec![
                    (JobKind::Edit, edit),
                    (JobKind::Batch, Arc::new(batch)),
                    (
                        JobKind::Gc,
                        Arc::new(GcHandler::new(engine.clone(), clock.gc())),
                    ),
                ],
                sink(&events),
            )
            .unwrap(),
        );
        let _ = slot.set(Arc::downgrade(&jobs));
        if start {
            jobs.start().unwrap();
        }
        Self {
            dir,
            lib,
            engine,
            jobs,
            durability,
            codecs,
            clock,
        }
    }

    /// 8 日たったことにして GC を動かす。
    fn gc(&self) {
        self.clock.set(Some(crate::time::now_ms() + 8 * DAY));
        let id = self.jobs.enqueue(JobKind::Gc, "{}".into()).unwrap();
        assert!(self.jobs.wait_idle(WAIT));
        self.clock.set(None);
        assert_done(&self.jobs.get(id).unwrap());
    }

    fn png(&self, seed: u64) -> (i64, Vec<u8>) {
        let bytes = sprite(seed);
        let (id, _) = add_item(&self.lib, &bytes, "png", &format!("絵{seed}"));
        (id, bytes)
    }

    /// 文書 `g` のすべてのノードを含めたレシピ（結び付け `bindings`）。
    fn recipe(&self, name: &str, g: &Graph, bindings: Vec<Binding>) -> i64 {
        let keep: Vec<NodeId> = g.nodes.iter().map(|n| n.id).collect();
        recipes::create_from_editor(
            self.lib.db(),
            self.engine.runtime().unwrap(),
            name,
            "",
            EditorPick {
                graph: g,
                keep: &keep,
                with_format: true,
                bindings,
                pre_steps: Vec::new(),
            },
        )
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
        let job = self.start(recipe, items, mode, false);
        assert!(self.jobs.wait_idle(WAIT));
        self.jobs.get(job).unwrap()
    }

    /// 対象の行（順に (item, state, code, version_id, out_item_id)）。
    fn rows(&self, job: i64) -> Vec<Row> {
        rows_of(&self.lib, job)
    }
}

fn rows_of(lib: &Library, job: i64) -> Vec<Row> {
    lib.db()
        .read(|c| {
            let mut stmt = c.prepare(
                "SELECT item_id, state, code, version_id, out_item_id FROM batch_items WHERE job_id = ?1 ORDER BY ord",
            )?;
            let rows = stmt.query_map([job], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .unwrap()
}

fn result_of(record: &JobRecord) -> Json {
    serde_json::from_str(record.result_json.as_deref().unwrap()).unwrap()
}

fn assert_done(record: &JobRecord) {
    assert_eq!(
        record.state,
        JobState::Done,
        "{:?} {:?}",
        record.message,
        record.error_code
    );
}

/// 一括で足したバージョン（job_id が空で、行の version_id が指すもの）の数。
fn batch_versions(lib: &Library, item: i64) -> usize {
    versions_of(lib, item)
        .iter()
        .filter(|v| v.version > 0 && v.job_id.is_none())
        .count()
}

/// B1：上書きの一括は、1 件ずつの保存と同じバイト列になり（バージョン 1・job_id は空・行の version_id がバージョンを指す）、バージョンの記録に
/// 一括の出どころ（ジョブ・レシピ）が残る。後のジョブ（サムネイル）を投入する。区切りの同期は件数より少ない回数で、出力の
/// ファイルは 1 件ずつ同期する。
#[test]
fn b1_overwrite_matches_the_single_save() {
    let env = BatchEnv::new();
    let g = doc(&[flip("vertical")], None);
    let recipe = env.recipe("反転", &g, Vec::new());
    let items: Vec<(i64, Vec<u8>)> = (1..=40).map(|k| env.png(k)).collect();
    let ids: Vec<i64> = items.iter().map(|(id, _)| *id).collect();
    let record = env.run(recipe, &ids, BatchMode::Overwrite);
    assert_done(&record);
    assert_eq!(result_of(&record)["counts"]["saved"], 40);
    let rows = env.rows(record.id);
    for ((id, png), row) in items.iter().zip(&rows) {
        assert_eq!((row.0, row.1.as_str()), (*id, "saved"));
        let vs = versions_of(&env.lib, *id);
        assert_eq!(vs.len(), 2);
        assert_eq!(vs[1].job_id, None);
        assert_eq!(row.3, Some(vs[1].id));
        assert_eq!(head(&env.lib, *id).hash, hash_of(&render_png(png, &g)));
        let rec = vs[1].record().unwrap();
        let batch = rec.batch.unwrap();
        assert_eq!(batch["job"], record.id);
        assert_eq!(batch["recipe"]["name"], "反転");
    }
    let barriers = env.durability.barriers.load(Ordering::SeqCst);
    assert!((2..40).contains(&barriers), "{barriers}");
    assert_eq!(env.durability.files.load(Ordering::SeqCst), 40);
    // サムネイルの pending は後のジョブが取得する（この場はサムネイルのジョブを登録していないので投入しない）
    assert_eq!(
        count(
            &env.lib,
            "SELECT count(*) FROM items WHERE thumb_state = 'pending'"
        ),
        40
    );
    assert_consistent(&env.lib);
}

/// B2：別名の一括は、名前の型「{名前} のコピー」で新しいアイテムを作り（表示名とファイル名の語幹は同じ）、行の out_item_id が
/// 指す。元のアイテムは変えない。
#[test]
fn b2_save_as_makes_named_copies() {
    let env = BatchEnv::new();
    let g = doc(&[flip("horizontal")], None);
    let recipe = env.recipe("反転", &g, Vec::new());
    let items: Vec<(i64, Vec<u8>)> = (1..=3).map(|k| env.png(k)).collect();
    let ids: Vec<i64> = items.iter().map(|(id, _)| *id).collect();
    let record = env.run(
        recipe,
        &ids,
        BatchMode::SaveAs {
            name: super::batch::DEFAULT_SAVE_AS_NAME.into(),
        },
    );
    assert_done(&record);
    for ((id, png), row) in items.iter().zip(env.rows(record.id)) {
        assert_eq!(row.1, "saved");
        let copy = row.4.unwrap();
        assert_ne!(copy, *id);
        let (title, name): (String, String) = env
            .lib
            .db()
            .read(|c| {
                Ok(c.query_row(
                    "SELECT title, original_name FROM items WHERE id = ?1",
                    [copy],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?)
            })
            .unwrap();
        let k = id;
        assert_eq!(title, format!("絵{k} のコピー"));
        assert_eq!(name, format!("絵{k} のコピー.png"));
        assert_eq!(head(&env.lib, copy).hash, hash_of(&render_png(png, &g)));
        assert!(versions_of(&env.lib, *id).is_empty(), "元は変えない");
    }
    assert_consistent(&env.lib);
}

/// B3：n 件コミットしたあとに強制終了しても（予告のあと・置いたあと・コミットのあと）、開き直すと pending の行から続け、
/// どのアイテムも一括のバージョンはちょうど 1 つ、行はすべて saved、食い違い 0。
#[test]
fn b3_a_crash_redoes_only_unfinished_items() {
    for at in [Fault::AfterAnnounce, Fault::AfterPlace, Fault::AfterCommit] {
        let env = BatchEnv::with(None, Some((2, at)), true);
        let g = doc(&[flip("vertical")], None);
        let recipe = env.recipe("反転", &g, Vec::new());
        let ids: Vec<i64> = (1..=6).map(|k| env.png(k).0).collect();
        let record = env.run(recipe, &ids, BatchMode::Overwrite);
        assert_eq!(record.state, JobState::Failed, "{at:?}");
        let job = record.id;
        let (dir, session) = reopen(env, job);
        let lib = session.library();
        let record = session.jobs().get(job).unwrap();
        assert_done(&record);
        for row in rows_of(lib, job) {
            assert_eq!(row.1, "saved", "{at:?}");
            assert_eq!(batch_versions(lib, row.0), 1, "{at:?} アイテム {}", row.0);
        }
        assert_consistent(lib);
        drop(session);
        drop(dir);
    }
}

/// 強制終了のあと（ジョブを実行中のまま）、同じ組で開き直してジョブが動き終えるのを待つ。
fn reopen(env: BatchEnv, job: i64) -> (tempfile::TempDir, LibrarySession) {
    env.lib
        .db()
        .write(move |tx| {
            tx.execute("UPDATE jobs SET state = 'running' WHERE id = ?1", [job])?;
            Ok(())
        })
        .unwrap();
    let BatchEnv {
        dir,
        lib,
        jobs,
        codecs,
        ..
    } = env;
    drop(jobs);
    let root = lib.layout().root().to_path_buf();
    lib.close();
    drop(lib);
    let factory = match codecs {
        Some(set) => FakeEngineFactory::with_codecs(set),
        None => FakeEngineFactory::default(),
    };
    let session = LibrarySession::open(
        &root,
        Arc::new(|_| {}),
        Services::new(Arc::new(FakeBackend)).with_engine(Arc::new(factory)),
    )
    .unwrap();
    session.wait_ready();
    assert!(session.jobs().wait_idle(WAIT));
    (dir, session)
}

/// B4・B5（待ちのまま）：動かす前に一時停止すると行はすべて pending のまま、再開すると処理する。待ちのまま中止すると残りの行は
/// canceled。
#[test]
fn b4_b5_idle_pause_and_cancel() {
    let env = BatchEnv::with(None, None, false);
    let g = doc(&[flip("vertical")], None);
    let recipe = env.recipe("反転", &g, Vec::new());
    let ids: Vec<i64> = (1..=8).map(|k| env.png(k).0).collect();
    let job = env.start(recipe, &ids, BatchMode::Overwrite, false);
    env.jobs.pause(job).unwrap();
    env.jobs.start().unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_eq!(env.jobs.get(job).unwrap().state, JobState::Paused);
    assert!(env.rows(job).iter().all(|r| r.1 == "pending"));
    env.jobs.resume(job).unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_done(&env.jobs.get(job).unwrap());
    for row in env.rows(job) {
        assert_eq!(row.1, "saved");
        assert_eq!(batch_versions(&env.lib, row.0), 1);
    }
    assert_eq!(
        env.lib.db().read(|c| pending_batch(c, ids[0])).unwrap(),
        None
    );
    let env2 = BatchEnv::with(None, None, false);
    let recipe2 = env2.recipe("反転", &g, Vec::new());
    let ids2: Vec<i64> = (30..=33).map(|k| env2.png(k).0).collect();
    let job2 = env2.start(recipe2, &ids2, BatchMode::Overwrite, false);
    env2.jobs.cancel(job2).unwrap();
    assert_eq!(env2.jobs.get(job2).unwrap().state, JobState::Canceled);
    assert!(env2.rows(job2).iter().all(|r| r.1 == "canceled"));
    assert_consistent(&env.lib);
    assert_consistent(&env2.lib);
}

/// アイテム `item` を待っている一括のジョブ。
fn job_of(lib: &Library, item: i64) -> i64 {
    lib.db().read(|c| pending_batch(c, item)).unwrap().unwrap()
}

/// `n` 回目（0 から）のコミットの直前に `act` するジョブの割り込み。
fn at_commit(
    n: usize,
    act: impl Fn(&JobManager, &Library, i64) + Send + Sync + 'static,
) -> JobsHook {
    let calls = AtomicUsize::new(0);
    Arc::new(move |jobs, lib, item| {
        if calls.fetch_add(1, Ordering::SeqCst) == n {
            act(jobs, lib, item);
        }
    })
}

/// B4・B12：動いている一括を一時停止すると、書き終えたものをコミットしてから止まり（その行は saved、バージョンはちょうど 1 つ）、残りは
/// pending のまま（バージョンはない）。一時停止の間、待っているアイテムはエディタで開かず（SavePending）、保存も投入しない（Busy）。
/// 再開すると残りだけを処理する（二重にしない）。
#[test]
fn b4_b12_pausing_a_running_batch_keeps_the_rest_pending() {
    let env = BatchEnv::with_jobs_hook(at_commit(2, |jobs, lib, item| {
        jobs.pause(job_of(lib, item)).unwrap();
    }));
    let g = doc(&[flip("vertical")], None);
    let recipe = env.recipe("反転", &g, Vec::new());
    let ids: Vec<i64> = (1..=40).map(|k| env.png(k).0).collect();
    let job = env.start(recipe, &ids, BatchMode::Overwrite, false);
    assert!(env.jobs.wait_idle(WAIT));
    assert_eq!(env.jobs.get(job).unwrap().state, JobState::Paused);
    let rows = env.rows(job);
    let saved: Vec<i64> = rows
        .iter()
        .filter(|r| r.1 == "saved")
        .map(|r| r.0)
        .collect();
    let waiting: Vec<i64> = rows
        .iter()
        .filter(|r| r.1 == "pending")
        .map(|r| r.0)
        .collect();
    assert!(saved.len() >= 3, "{rows:?}");
    assert!(!waiting.is_empty(), "{rows:?}");
    assert_eq!(saved.len() + waiting.len(), ids.len(), "{rows:?}");
    for id in &saved {
        assert_eq!(batch_versions(&env.lib, *id), 1);
    }
    for id in &waiting {
        assert_eq!(batch_versions(&env.lib, *id), 0);
    }
    // B12：待っているアイテムは開かない・保存を投入しない
    let w = waiting[0];
    assert_eq!(
        env.lib
            .db()
            .read(|c| super::save::pending_save(c, w))
            .unwrap(),
        Some(job)
    );
    let opened = super::editor::open(
        &super::editor::EditorEnv {
            library: &env.lib,
            jobs: &env.jobs,
            engine: &env.engine,
        },
        &super::editor::OpenRequest {
            item_id: w,
            viewport: super::editor::Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    );
    assert!(
        matches!(opened, Err(super::editor::EditorError::SavePending { job: j }) if j == job),
        "{:?}",
        opened.err()
    );
    assert!(env.engine.current_editor().is_none());
    let save = super::save::start_save(
        env.lib.db(),
        &env.jobs,
        &super::save::SaveRequest {
            item_id: w,
            base: super::save::Base {
                hash: head(&env.lib, w).hash,
                version: 0,
            },
            action: super::save::SaveAction::Overwrite {
                graph: doc(&[flip("horizontal")], None),
            },
        },
    );
    assert!(matches!(save, Err(crate::CoreError::Busy(_))), "{save:?}");
    // 再開すると残りだけ
    env.jobs.resume(job).unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_done(&env.jobs.get(job).unwrap());
    for row in env.rows(job) {
        assert_eq!(row.1, "saved");
        assert_eq!(batch_versions(&env.lib, row.0), 1, "アイテム {}", row.0);
    }
    assert_consistent(&env.lib);
}

/// B5：動いている一括を中止すると、中止の前にコミットした行は saved のまま残り（バージョンはちょうど 1 つ）、まとまりの残りと書き終えた
/// 分は落として、残りの行はすべて canceled（バージョンはない）。staging に書きかけを残さない。
#[test]
fn b5_canceling_a_running_batch_keeps_the_finished_rows() {
    let env = BatchEnv::with_jobs_hook(at_commit(2, |jobs, lib, item| {
        jobs.cancel(job_of(lib, item)).unwrap();
    }));
    let g = doc(&[flip("vertical")], None);
    let recipe = env.recipe("反転", &g, Vec::new());
    let ids: Vec<i64> = (1..=40).map(|k| env.png(k).0).collect();
    let job = env.start(recipe, &ids, BatchMode::Overwrite, false);
    assert!(env.jobs.wait_idle(WAIT));
    let record = env.jobs.get(job).unwrap();
    assert_eq!(record.state, JobState::Canceled);
    let counts = &result_of(&record)["counts"];
    assert_eq!(
        (counts["saved"].clone(), counts["canceled"].clone()),
        (json!(3), json!(37)),
        "{counts}"
    );
    for row in env.rows(job) {
        let want = usize::from(row.1 == "saved");
        assert!(row.1 == "saved" || row.1 == "canceled", "{row:?}");
        assert_eq!(batch_versions(&env.lib, row.0), want, "{row:?}");
    }
    assert_consistent(&env.lib);
}

/// 中止を書いたあとにアプリが終わる（行は canceled、ジョブは実行中のまま）と、開き直した一括は残りを適用せずに中止で終える。
#[test]
fn a_batch_canceled_before_a_crash_stays_canceled() {
    let env = BatchEnv::with(None, None, false);
    let g = doc(&[flip("vertical")], None);
    let recipe = env.recipe("反転", &g, Vec::new());
    let ids: Vec<i64> = (1..=4).map(|k| env.png(k).0).collect();
    let job = env.start(recipe, &ids, BatchMode::Overwrite, false);
    env.lib
        .db()
        .write(move |tx| {
            tx.execute(
                "UPDATE batch_items SET state = 'canceled', finished_at = 1 WHERE job_id = ?1 AND ord >= 2",
                [job],
            )?;
            Ok(())
        })
        .unwrap();
    let (dir, session) = reopen(env, job);
    let lib = session.library();
    assert_eq!(session.jobs().get(job).unwrap().state, JobState::Canceled);
    let states: Vec<String> = rows_of(lib, job).into_iter().map(|r| r.1).collect();
    assert_eq!(states, ["canceled"; 4]);
    for id in ids {
        assert_eq!(batch_versions(lib, id), 0);
    }
    assert_consistent(lib);
    drop(session);
    drop(dir);
}

/// 保存のジョブの代わり：一括が実行中でなくなる（譲って待ちに戻る・止まる）まで動き続け、見えたら終わる。
struct WaitsForTheBatch {
    /// 一括が待ちに戻ったのを見た。
    saw_queued: Arc<AtomicBool>,
}

impl JobHandler for WaitsForTheBatch {
    fn run(&self, ctx: &JobContext) -> crate::Result<JobEnd> {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            let state: Option<String> = ctx.library().db().read(|c| {
                Ok(c.query_row(
                    "SELECT state FROM jobs WHERE kind = 'batch' ORDER BY id DESC LIMIT 1",
                    [],
                    |r| r.get(0),
                )?)
            })?;
            match state.as_deref() {
                Some("queued") => {
                    self.saw_queued.store(true, Ordering::SeqCst);
                    break;
                }
                Some("running") => {}
                _ => break,
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(JobEnd::Done {
            result_json: "{}".into(),
            message: None,
        })
    }
}

/// B13：保存のジョブが投入されると、一括はまとまりの区切りで譲り（書き終えたものをコミットし、準備の途中のものは落として行は pending の
/// まま）、待ちに戻る。保存が終わると残りの pending の行から続ける（どの行もちょうど 1 回）。
#[test]
fn b13_a_batch_yields_to_a_save_and_resumes() {
    let saw_queued = Arc::new(AtomicBool::new(false));
    let env = BatchEnv::build(
        None,
        None,
        true,
        Hooks {
            jobs: Some(at_commit(0, |jobs, _, _| {
                jobs.enqueue(JobKind::Edit, "{}".into()).unwrap();
            })),
            edit: Some(Arc::new(WaitsForTheBatch {
                saw_queued: saw_queued.clone(),
            })),
            ..Hooks::default()
        },
    );
    let g = doc(&[flip("vertical")], None);
    let recipe = env.recipe("反転", &g, Vec::new());
    let ids: Vec<i64> = (1..=40).map(|k| env.png(k).0).collect();
    let record = env.run(recipe, &ids, BatchMode::Overwrite);
    assert_done(&record);
    assert!(saw_queued.load(Ordering::SeqCst), "一括が譲らなかった");
    for row in env.rows(record.id) {
        assert_eq!(row.1, "saved");
        assert_eq!(batch_versions(&env.lib, row.0), 1, "アイテム {}", row.0);
    }
    let log = std::fs::read_to_string(env.lib.layout().job_log_path(record.id)).unwrap();
    assert!(log.contains("ほかのジョブに譲るため中断"), "{log}");
    assert_eq!(log.matches("開始").count(), 2, "{log}");
    assert_consistent(&env.lib);
}

/// B13（譲ると決めたあとの中止）：保存のジョブが投入されたのと同じときに中止を受けると、中止が優先される（保存のあとに再開しない。
/// 残りの行は canceled）。
#[test]
fn b13_a_cancel_wins_over_yielding() {
    let env = BatchEnv::build(
        None,
        None,
        true,
        Hooks {
            jobs: Some(at_commit(0, |jobs, lib, item| {
                jobs.enqueue(JobKind::Edit, "{}".into()).unwrap();
                jobs.cancel(job_of(lib, item)).unwrap();
            })),
            edit: Some(Arc::new(WaitsForTheBatch {
                saw_queued: Arc::default(),
            })),
            ..Hooks::default()
        },
    );
    let g = doc(&[flip("vertical")], None);
    let recipe = env.recipe("反転", &g, Vec::new());
    let ids: Vec<i64> = (1..=40).map(|k| env.png(k).0).collect();
    let record = env.run(recipe, &ids, BatchMode::Overwrite);
    assert_eq!(record.state, JobState::Canceled);
    let rows = env.rows(record.id);
    assert_eq!(
        rows.iter().filter(|r| r.1 == "saved").count(),
        1,
        "{rows:?}"
    );
    assert_eq!(
        rows.iter().filter(|r| r.1 == "canceled").count(),
        39,
        "{rows:?}"
    );
    assert_consistent(&env.lib);
}

/// ワーカーの 1 件が panic しても、その行を failed（Internal）にして先へ進み、ジョブは終わる（配った数が戻らず止まらない）。
#[test]
fn a_panicking_item_fails_alone() {
    let bad = Arc::new(AtomicI64::new(-1));
    let target = bad.clone();
    let env = BatchEnv::build(
        None,
        None,
        true,
        Hooks {
            prepare: Some(Arc::new(move |_, item| {
                if item == target.load(Ordering::SeqCst) {
                    panic!("試験の panic");
                }
            })),
            ..Hooks::default()
        },
    );
    let g = doc(&[flip("vertical")], None);
    let recipe = env.recipe("反転", &g, Vec::new());
    let ids: Vec<i64> = (1..=6).map(|k| env.png(k).0).collect();
    bad.store(ids[2], Ordering::SeqCst);
    let record = env.run(recipe, &ids, BatchMode::Overwrite);
    assert_done(&record);
    for row in env.rows(record.id) {
        if row.0 == ids[2] {
            assert_eq!(
                (row.1.as_str(), row.2.as_deref()),
                ("failed", Some("Internal"))
            );
        } else {
            assert_eq!(row.1, "saved", "{row:?}");
        }
    }
    assert_consistent(&env.lib);
}

/// 準備の途中（ヘッドを読んだあと）でゴミ箱に入れられたアイテムは、ヘッドを読み直してやり直し、skipped（Trashed）になる（failed にしない）。
#[test]
fn an_item_trashed_while_preparing_is_skipped_as_trashed() {
    let once = Arc::new(AtomicBool::new(false));
    let env = BatchEnv::build(
        None,
        None,
        true,
        Hooks {
            prepare: Some(Arc::new(move |lib, item| {
                if !once.swap(true, Ordering::SeqCst) {
                    lib.db()
                        .write(move |tx| {
                            tx.execute("UPDATE items SET trashed_at = 1 WHERE id = ?1", [item])?;
                            Ok(())
                        })
                        .unwrap();
                }
            })),
            ..Hooks::default()
        },
    );
    let g = doc(&[flip("vertical")], None);
    let recipe = env.recipe("反転", &g, Vec::new());
    let (a, _) = env.png(1);
    let record = env.run(recipe, &[a], BatchMode::Overwrite);
    assert_done(&record);
    let row = &env.rows(record.id)[0];
    assert_eq!(
        (row.1.as_str(), row.2.as_deref()),
        ("skipped", Some("Trashed")),
        "{row:?}"
    );
    assert_eq!(batch_versions(&env.lib, a), 0);
    assert_consistent(&env.lib);
}

/// B10：区切りの同期は、まとまりのコミットの前に取る（どのコミットの前にも 1 回以上取っていて、1 回の区切りでコミットするのは
/// 32 件まで）。件数の 32 で区切るので、70 件なら 3 回以上。
#[test]
fn b10_a_barrier_precedes_each_group() {
    let env = BatchEnv::new();
    let g = doc(&[flip("vertical")], None);
    let recipe = env.recipe("反転", &g, Vec::new());
    let ids: Vec<i64> = (1..=70).map(|k| env.png(k).0).collect();
    let record = env.run(recipe, &ids, BatchMode::Overwrite);
    assert_done(&record);
    let at = env.durability.at_commit.lock().unwrap().clone();
    assert_eq!(at.len(), 70);
    assert!(at[0] >= 1, "{at:?}");
    assert!(at.windows(2).all(|w| w[0] <= w[1]), "{at:?}");
    let mut per: std::collections::BTreeMap<usize, usize> = Default::default();
    for b in &at {
        *per.entry(*b).or_default() += 1;
    }
    assert!(
        per.values().all(|n| *n <= super::batch::GROUP_ITEMS),
        "{per:?}"
    );
    assert!(env.durability.barriers.load(Ordering::SeqCst) >= 3);
    assert_consistent(&env.lib);
}

/// B3（別名）：別名の一括を n 件コミットしたあとに強制終了しても、開き直すとどの元にもコピーはちょうど 1 つ（行の out_item_id が
/// 指す）。
#[test]
fn b3_a_crash_in_a_save_as_batch_makes_each_copy_once() {
    for at in [Fault::AfterAnnounce, Fault::AfterPlace, Fault::AfterCommit] {
        let env = BatchEnv::with(None, Some((2, at)), true);
        let g = doc(&[flip("vertical")], None);
        let recipe = env.recipe("反転", &g, Vec::new());
        let ids: Vec<i64> = (1..=6).map(|k| env.png(k).0).collect();
        let record = env.run(
            recipe,
            &ids,
            BatchMode::SaveAs {
                name: super::batch::DEFAULT_SAVE_AS_NAME.into(),
            },
        );
        assert_eq!(record.state, JobState::Failed, "{at:?}");
        let job = record.id;
        let (dir, session) = reopen(env, job);
        let lib = session.library();
        assert_done(&session.jobs().get(job).unwrap());
        let rows = rows_of(lib, job);
        let mut copies: Vec<i64> = rows.iter().map(|r| r.4.unwrap()).collect();
        assert!(rows.iter().all(|r| r.1 == "saved"), "{at:?} {rows:?}");
        copies.sort();
        copies.dedup();
        assert_eq!(copies.len(), ids.len(), "{at:?}");
        assert_eq!(
            count(
                lib,
                "SELECT count(*) FROM items WHERE title LIKE '% のコピー'"
            ),
            ids.len() as i64,
            "{at:?}"
        );
        for id in &ids {
            assert!(versions_of(lib, *id).is_empty(), "元は変えない");
        }
        assert_consistent(lib);
        drop(session);
        drop(dir);
    }
}

/// B6：スキップする規則。ゴミ箱・前の保存が終わっていない・上書きで下書きがある（含めると適用する）・上書きで書けない形式（ダミーの
/// HEIC。別名なら PNG で書く）。
#[test]
fn b6_skip_rules() {
    let decoder = heic_decoder(false);
    let set = heic_codecs(&decoder);
    let env = BatchEnv::with(Some(set), None, true);
    let g = doc(&[flip("vertical")], None);
    let recipe = env.recipe("反転", &g, Vec::new());
    let (trashed, _) = env.png(1);
    let (pending, _) = env.png(2);
    let (drafted, _) = env.png(3);
    let (heic, _) = add_item(&env.lib, b"fake heic bytes", "heic", "写真");
    env.lib
        .db()
        .write(move |tx| {
            tx.execute("UPDATE items SET trashed_at = 1 WHERE id = ?1", [trashed])?;
            // 前の保存（一時停止のまま）
            tx.execute(
                "INSERT INTO jobs (kind, state, input_json, created_at) VALUES ('edit', 'paused', ?1, 1)",
                [format!(
                    r#"{{"v":1,"itemId":{pending},"base":{{"hash":"{}","version":0}},"action":{{"type":"revert","to":0}}}}"#,
                    "00".repeat(32)
                )],
            )?;
            Ok(())
        })
        .unwrap();
    super::drafts::save(
        env.lib.db(),
        drafted,
        &doc(&[flip("horizontal")], None),
        super::save::Base {
            hash: head(&env.lib, drafted).hash,
            version: 0,
        },
        None,
    )
    .unwrap();
    let ids = [trashed, pending, drafted, heic];
    let record = env.run(recipe, &ids, BatchMode::Overwrite);
    assert_done(&record);
    let codes: Vec<(String, Option<String>)> = env
        .rows(record.id)
        .into_iter()
        .map(|r| (r.1, r.2))
        .collect();
    assert_eq!(
        codes,
        vec![
            ("skipped".into(), Some("Trashed".into())),
            ("skipped".into(), Some("SavePending".into())),
            ("skipped".into(), Some("Draft".into())),
            ("skipped".into(), Some("FormatUnavailable".into())),
        ]
    );
    // 下書きを含める・別名なら書けない形式を PNG で
    let job = env.start(recipe, &[drafted], BatchMode::Overwrite, true);
    assert!(env.jobs.wait_idle(WAIT));
    assert_eq!(env.rows(job)[0].1, "saved");
    let record = env.run(
        recipe,
        &[heic],
        BatchMode::SaveAs {
            name: "{名前} の PNG".into(),
        },
    );
    let row = &env.rows(record.id)[0];
    assert_eq!(row.1, "saved", "{row:?}");
    assert_eq!(head(&env.lib, row.4.unwrap()).ext, "png");
    // 前の保存のジョブは動かさずに消しておく（整合性の確認のため）
    env.lib
        .db()
        .write(|tx| {
            tx.execute("UPDATE jobs SET state = 'canceled' WHERE kind = 'edit'", [])?;
            Ok(())
        })
        .unwrap();
    assert_consistent(&env.lib);
}

/// B8：編集済みのアイテムにはヘッドの文書の末尾に連結する（バージョン 2 の文書はヘッドの操作とレシピの操作。値は両方を適用したもの）。
#[test]
fn b8_edited_items_compose_onto_the_head() {
    let env = BatchEnv::new();
    let (a, png) = env.png(5);
    let save = super::save::start_save(
        env.lib.db(),
        &env.jobs,
        &super::save::SaveRequest {
            item_id: a,
            base: super::save::Base {
                hash: head(&env.lib, a).hash,
                version: 0,
            },
            action: super::save::SaveAction::Overwrite {
                graph: doc(&[flip("horizontal")], None),
            },
        },
    )
    .unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_done(&env.jobs.get(save).unwrap());
    let recipe = env.recipe("縦", &doc(&[flip("vertical")], None), Vec::new());
    let record = env.run(recipe, &[a], BatchMode::Overwrite);
    assert_done(&record);
    let both = doc(&[flip("horizontal"), flip("vertical")], None);
    assert_eq!(head(&env.lib, a).hash, hash_of(&render_png(&png, &both)));
    let v2 = versions_of(&env.lib, a)[2].clone();
    let g = env
        .engine
        .runtime()
        .unwrap()
        .preview(|e| env.lib.db().read(|c| super::versions::doc_of(c, e, a, 2)))
        .unwrap();
    let ops: Vec<&str> = g.nodes.iter().map(|n| n.op.as_str()).collect();
    assert_eq!(ops, ["image.flip", "image.flip"]);
    assert_eq!(v2.base_version, Some(1));
    assert_consistent(&env.lib);
}

/// B9：結び付けは素材の設定から（格子で切って並べ直す）。設定のないアイテムは適用できない（skipped）。
#[test]
fn b9_bindings_read_the_asset_settings() {
    let env = BatchEnv::new();
    let mut g = Graph::new_single();
    g.push_linear(
        "sprite.split_grid",
        1,
        json!({ "grid": { "cellW": 8, "cellH": 8, "offsetX": 0, "offsetY": 0, "gapX": 0, "gapY": 0 },
                "durationMs": 100, "skipEmpty": false }),
        0,
    )
    .unwrap();
    g.push_linear(
        "sprite.pack_grid",
        1,
        json!({ "columns": 1, "gapX": 0, "gapY": 0, "fill": null }),
        0,
    )
    .unwrap();
    let bind = Binding {
        node: NodeId(1),
        param: "grid".into(),
        part: None,
        from: Source::Setting {
            key: SettingKey::Grid,
        },
    };
    let recipe = env.recipe("並べ直す", &g, vec![bind]);
    let (with, _) = env.png(7);
    let (without, _) = env.png(8);
    env.lib
        .db()
        .write(move |tx| {
            crate::asset::set_settings(
                tx,
                &[with],
                &crate::asset::SettingsPatch {
                    grid: Some(crate::asset::Change::Set(crate::asset::GridSetting {
                        cell_w: 4,
                        cell_h: 4,
                        offset_x: 0,
                        offset_y: 0,
                        gap_x: 0,
                        gap_y: 0,
                        count: None,
                    })),
                    ..Default::default()
                },
                1,
            )?;
            Ok(())
        })
        .unwrap();
    let record = env.run(recipe, &[with, without], BatchMode::Overwrite);
    assert_done(&record);
    let rows = env.rows(record.id);
    assert_eq!(rows[0].1, "saved", "{rows:?}");
    assert_eq!(
        (rows[1].1.as_str(), rows[1].2.as_deref()),
        ("skipped", Some("NotApplicable"))
    );
    let rec = versions_of(&env.lib, with)[1].record().unwrap();
    let bound = &rec.batch.unwrap()["bound"];
    assert!(bound.to_string().contains("grid"), "{bound}");
    assert_consistent(&env.lib);
}

/// B11：前回 OS のデコーダで読んでいる途中で落ちた行（decoding = 1）は、開き直すと failed（Crashed）にして先へ進む。
#[test]
fn b11_a_row_that_crashed_while_decoding_fails_once() {
    let env = BatchEnv::with(None, None, false);
    let g = doc(&[flip("vertical")], None);
    let recipe = env.recipe("反転", &g, Vec::new());
    let ids: Vec<i64> = (1..=3).map(|k| env.png(k).0).collect();
    let job = env.start(recipe, &ids, BatchMode::Overwrite, false);
    env.lib
        .db()
        .write(move |tx| {
            tx.execute(
                "UPDATE batch_items SET decoding = 1 WHERE job_id = ?1 AND ord = 1",
                [job],
            )?;
            Ok(())
        })
        .unwrap();
    env.jobs.start().unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    let states: Vec<(String, Option<String>)> =
        env.rows(job).into_iter().map(|r| (r.1, r.2)).collect();
    assert_eq!(
        states,
        vec![
            ("saved".into(), None),
            ("failed".into(), Some("Crashed".into())),
            ("saved".into(), None),
        ]
    );
    assert_consistent(&env.lib);
}

/// B14：動いている一括のレシピの文書は、レシピを消しても GC の部品の片付けが残す（ジョブの入力のコピー）。
#[test]
fn b14_gc_keeps_the_recipe_of_a_pending_batch() {
    let env = BatchEnv::with(None, None, false);
    let g = doc(&[flip("vertical")], None);
    let recipe = env.recipe("反転", &g, Vec::new());
    let (a, _) = env.png(1);
    let doc_root = env.lib.db().read(|c| recipes::doc_root(c, recipe)).unwrap();
    let job = env.start(recipe, &[a], BatchMode::Overwrite, false);
    env.lib
        .db()
        .write(move |tx| recipes::delete(tx, recipe))
        .unwrap();
    let roots = env.lib.db().read(|c| super::save::gc_roots(c, 0)).unwrap();
    assert!(roots.contains(&doc_root));
    env.lib
        .db()
        .write(move |tx| super::gc::sweep_parts(tx, super::gc::Scope::All, &roots))
        .unwrap();
    // レシピを消しても、一括はコピーで動く
    env.jobs.start().unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_done(&env.jobs.get(job).unwrap());
    assert_eq!(env.rows(job)[0].1, "saved");
    assert_consistent(&env.lib);
}

/// B15：音声はストリーミングで書く（WAV → WAV）。一括のバージョンは job_id が空で、行の version_id が指す。
#[test]
fn b15_audio_items_stream() {
    let env = BatchEnv::new();
    let pinned = CodecSet::pinned();
    let ids: Vec<i64> = (0..3)
        .map(|k| {
            let bytes = noise_file(&pinned, "wav", 2, 9_000, 70 + k);
            add_audio(&env.lib, &bytes, "wav", &format!("音{k}")).0
        })
        .collect();
    let recipe = env.recipe("下げる", &audio_doc(-3.0, None), Vec::new());
    let record = env.run(recipe, &ids, BatchMode::Overwrite);
    assert_done(&record);
    for row in env.rows(record.id) {
        assert_eq!(row.1, "saved", "{row:?}");
        assert_eq!(batch_versions(&env.lib, row.0), 1);
    }
    let _ = NoMonitor;
    let _ = params![1];
    assert_consistent(&env.lib);
}

/// B16（M17 段 9。roadmap M17 の完了条件「一括加工のレシピで EQ を使える」「保存・一括の値は先頭から順に流した参照と
/// ビット一致する」）：イコライザを含むレシピ（最小位相は状態の表のストリーミング求解、直線位相は重なり保存のブロック。どちらも後ろに
/// 正規化）を、音声のアイテム（WAV のステレオ・FLAC のモノラル）に上書き・別名で適用すると、書いたファイルが同じ文書を全体で
/// 1 回描いた値（先頭から順に流した正）を書いたものと同じバイト列になる。画像のアイテムは適用せずにスキップし（NotApplicable）、
/// 事前チェックは同じ見込みと 0 でないメモリの見積もりを出す。
#[test]
fn b16_eq_recipes_match_the_sequential_render() {
    let env = BatchEnv::new();
    let pinned = CodecSet::pinned();
    let modes = [
        ("minimum", BatchMode::Overwrite),
        (
            "linear",
            BatchMode::SaveAs {
                name: super::batch::DEFAULT_SAVE_AS_NAME.into(),
            },
        ),
    ];
    for (n, (phase, mode)) in modes.into_iter().enumerate() {
        // 編集済みのアイテムにはヘッドの文書の末尾に連結する（B8）ので、向きごとに未編集のアイテムを置く
        let sources: Vec<(i64, [u8; 32], Value, &str)> =
            [("wav", 2u16, 3 * 65_536 + 77), ("flac", 1, 70_001)]
                .iter()
                .enumerate()
                .map(|(k, &(format, channels, frames))| {
                    let seed = 160 + 10 * n as u64 + k as u64;
                    let bytes = noise_file(&pinned, format, channels, frames, seed);
                    let (id, hash) = add_audio(&env.lib, &bytes, format, &format!("音{n}-{k}"));
                    (id, hash, decode_pinned(&bytes, format), format)
                })
                .collect();
        let (picture, _) = env.png(1 + n as u64);
        let mut ids: Vec<i64> = sources.iter().map(|s| s.0).collect();
        ids.push(picture);
        let g = eq_doc(phase, None);
        let recipe = env.recipe(&format!("イコライザ（{phase}）"), &g, Vec::new());
        let p = precheck_of(
            &env,
            RecipeSource::Recipe(recipe),
            &ids,
            mode.clone(),
            false,
        );
        assert!(
            p.memory_peak > 0 && p.memory_peak <= p.memory_budget,
            "{phase}：{} / {}",
            p.memory_peak,
            p.memory_budget
        );
        let record = env.run(recipe, &ids, mode.clone());
        assert_done(&record);
        assert_eq!(predicted(&p), outcomes(&env, record.id), "{phase}");
        let rows = env.rows(record.id);
        for ((item, hash, value, format), row) in sources.iter().zip(&rows) {
            assert_eq!(
                (row.0, row.1.as_str()),
                (*item, "saved"),
                "{phase}：{row:?}"
            );
            let out = match &mode {
                BatchMode::Overwrite => *item,
                _ => row.4.unwrap(),
            };
            let (want, _, _, _) = whole_path(&pinned, value.clone(), *hash, &g, format);
            assert_eq!(
                head(&env.lib, out).hash,
                hash_of(&want),
                "{phase}：{format} の値が先頭から流した正と違う"
            );
        }
        assert_eq!(
            (rows[2].0, rows[2].1.as_str(), rows[2].2.as_deref()),
            (picture, "skipped", Some("NotApplicable")),
            "{phase}"
        );
    }
    assert_consistent(&env.lib);
}

/// B17（M18 段 6。roadmap M18 の完了条件「一括加工で 1,000 件にコンプ＋リミッターをかけられる」の値の側）：コンプ →
/// リミッター（正規化を挟む）と、ダイナミック EQ → リミッターのレシピ（[`dyn_doc`]）を、音声のアイテム（WAV のステレオ・
/// FLAC のモノラル）に上書き・別名で適用すると、書いたファイルが同じ文書を全体で 1 回描いた値（先頭から順に流した正）を
/// 書いたものと同じバイト列になる。画像のアイテムは適用せずにスキップし（NotApplicable）、事前チェックは同じ見込みと 0 でない
/// メモリの見積もりを出す。1,000 件の通し（時間・メモリ・エディタの保存とのバイト一致）は `kura-devtools bench batch --audio`。
#[test]
fn b17_dynamics_recipes_match_the_sequential_render() {
    let env = BatchEnv::new();
    let pinned = CodecSet::pinned();
    let modes = [
        ("compress-limit", BatchMode::Overwrite),
        (
            "eq-dynamic",
            BatchMode::SaveAs {
                name: super::batch::DEFAULT_SAVE_AS_NAME.into(),
            },
        ),
    ];
    for (n, (kind, mode)) in modes.into_iter().enumerate() {
        let sources: Vec<(i64, [u8; 32], Value, &str)> =
            [("wav", 2u16, 3 * 65_536 + 77), ("flac", 1, 70_001)]
                .iter()
                .enumerate()
                .map(|(k, &(format, channels, frames))| {
                    let seed = 260 + 10 * n as u64 + k as u64;
                    let bytes = noise_file(&pinned, format, channels, frames, seed);
                    let (id, hash) = add_audio(&env.lib, &bytes, format, &format!("音{n}-{k}"));
                    (id, hash, decode_pinned(&bytes, format), format)
                })
                .collect();
        let (picture, _) = env.png(11 + n as u64);
        let mut ids: Vec<i64> = sources.iter().map(|s| s.0).collect();
        ids.push(picture);
        let g = dyn_doc(kind, None);
        let recipe = env.recipe(&format!("ダイナミクス（{kind}）"), &g, Vec::new());
        let p = precheck_of(
            &env,
            RecipeSource::Recipe(recipe),
            &ids,
            mode.clone(),
            false,
        );
        assert!(
            p.memory_peak > 0 && p.memory_peak <= p.memory_budget,
            "{kind}：{} / {}",
            p.memory_peak,
            p.memory_budget
        );
        let record = env.run(recipe, &ids, mode.clone());
        assert_done(&record);
        assert_eq!(predicted(&p), outcomes(&env, record.id), "{kind}");
        let rows = env.rows(record.id);
        for ((item, hash, value, format), row) in sources.iter().zip(&rows) {
            assert_eq!((row.0, row.1.as_str()), (*item, "saved"), "{kind}：{row:?}");
            let out = match &mode {
                BatchMode::Overwrite => *item,
                _ => row.4.unwrap(),
            };
            let (want, _, _, _) = whole_path(&pinned, value.clone(), *hash, &g, format);
            assert_eq!(
                head(&env.lib, out).hash,
                hash_of(&want),
                "{kind}：{format} の値が先頭から流した正と違う"
            );
        }
        assert_eq!(
            (rows[2].0, rows[2].1.as_str(), rows[2].2.as_deref()),
            (picture, "skipped", Some("NotApplicable")),
            "{kind}"
        );
    }
    assert_consistent(&env.lib);
}

/// 一括の外で 1 件を上書きする場（土台の競合を起こす割り込みが使う）。
struct Other<'a>(&'a Library);

impl super::save::UnitCx for Other<'_> {
    fn library(&self) -> &Library {
        self.0
    }

    fn control(&self) -> crate::jobs::Control {
        crate::jobs::Control::Continue
    }

    fn progress(&self, _: f64, _: &str) {}

    fn log(&self, _: &str) {}

    fn mark(&self, _: &str, _: f64, _: &str) -> crate::Result<()> {
        Ok(())
    }

    fn job(&self) -> i64 {
        9999
    }

    fn version_job(&self) -> Option<i64> {
        None
    }

    fn tag(&self) -> String {
        "other".into()
    }
}

/// `lib` のアイテム `item` を、一括の外で反転して上書きする（ヘッドのバージョンが 1 つ進む）。
fn overwrite_outside(lib: &Library, engine: &Arc<EngineServices>, item: i64) {
    let saver = super::save::Saver::new(engine.clone());
    let unit = Other(lib);
    let g = doc(&[flip("horizontal")], None);
    let parts = kura_engine::doc_parts::split(&g).unwrap();
    let root = parts.root;
    lib.db()
        .write(move |tx| super::store::put_doc(tx, &parts, 1))
        .unwrap();
    let h = head(lib, item);
    let written = match saver
        .prepare(
            &unit,
            super::save::Mode::Overwrite,
            item,
            super::save::Base {
                hash: h.hash,
                version: h.version,
            },
            root,
            None,
        )
        .unwrap()
    {
        super::save::Flow::Go(w) => w,
        super::save::Flow::Stop(_) => panic!("止まりました"),
    };
    saver
        .commit(&unit, written, Arc::new(|_, _| Ok(())))
        .unwrap();
}

/// B7：準備してからコミットするまでにヘッドが変われば（一括の外の保存）、1 回だけヘッドを読み直してやり直し、新しいヘッドの文書の末尾に連結する。
/// コミットのたびに変わり続ければ、2 回目で skipped（Conflict）にして先へ進む。
#[test]
fn b7_a_conflict_is_retried_once() {
    // 1 回だけ変わる
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let env = BatchEnv::with_hook(Arc::new(move |lib, engine, item| {
        if seen.fetch_add(1, Ordering::SeqCst) == 0 {
            overwrite_outside(lib, engine, item);
        }
    }));
    let (a, png) = env.png(9);
    let recipe = env.recipe("縦", &doc(&[flip("vertical")], None), Vec::new());
    let record = env.run(recipe, &[a], BatchMode::Overwrite);
    assert_done(&record);
    assert_eq!(env.rows(record.id)[0].1, "saved");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "やり直して 2 回コミットした"
    );
    let both = doc(&[flip("horizontal"), flip("vertical")], None);
    assert_eq!(head(&env.lib, a).hash, hash_of(&render_png(&png, &both)));
    let vs = versions_of(&env.lib, a);
    assert_eq!(vs.len(), 3);
    assert_eq!((vs[2].base_version, vs[2].job_id), (Some(1), None));
    assert_consistent(&env.lib);
    // 変わり続ける
    let env = BatchEnv::with_hook(Arc::new(overwrite_outside));
    let (b, _) = env.png(10);
    let recipe = env.recipe("縦", &doc(&[flip("vertical")], None), Vec::new());
    let record = env.run(recipe, &[b], BatchMode::Overwrite);
    assert_done(&record);
    let row = &env.rows(record.id)[0];
    assert_eq!(
        (row.1.as_str(), row.2.as_deref()),
        ("skipped", Some("Conflict"))
    );
    // 一括のバージョンは足さない（行はバージョンを指さず、バージョンは元と一括の外の 2 回だけ）
    assert_eq!(row.3, None);
    assert_eq!(versions_of(&env.lib, b).len(), 3);
    assert_consistent(&env.lib);
}

/// kura-engine のフィクスチャ（他のツールで作ったファイル）。
fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../kura-engine/fixtures")
            .join(name),
    )
    .unwrap()
}

/// 格子で切って縦に並べ直すレシピの文書（格子は `grid`）。
fn regrid(grid: Json) -> Graph {
    let mut g = Graph::new_single();
    g.push_linear(
        "sprite.split_grid",
        1,
        json!({ "grid": grid, "durationMs": 100, "skipEmpty": false }),
        0,
    )
    .unwrap();
    g.push_linear(
        "sprite.pack_grid",
        1,
        json!({ "columns": 1, "gapX": 0, "gapY": 0, "fill": null }),
        0,
    )
    .unwrap();
    g
}

/// 格子の設定を素材に置く。
fn set_grid(lib: &Library, item: i64, g: crate::asset::GridSetting) {
    lib.db()
        .write(move |tx| {
            crate::asset::set_settings(
                tx,
                &[item],
                &crate::asset::SettingsPatch {
                    grid: Some(crate::asset::Change::Set(g)),
                    ..Default::default()
                },
                1,
            )?;
            Ok(())
        })
        .unwrap();
}

fn grid_binding() -> Binding {
    Binding {
        node: NodeId(1),
        param: "grid".into(),
        part: None,
        from: Source::Setting {
            key: SettingKey::Grid,
        },
    }
}

/// B9（値）：結び付けた格子の値（幅と高さ・ずらしと間が違う）が出力に効く。素材の設定の値をそのまま書いた文書で描いたものと
/// 同じバイト列。
#[test]
fn b9_bound_values_reach_the_output() {
    let env = BatchEnv::new();
    let recipe = env.recipe(
        "並べ直す",
        &regrid(
            json!({ "cellW": 8, "cellH": 8, "offsetX": 0, "offsetY": 0, "gapX": 0, "gapY": 0 }),
        ),
        vec![grid_binding()],
    );
    let (a, png) = env.png(7);
    set_grid(
        &env.lib,
        a,
        crate::asset::GridSetting {
            cell_w: 6,
            cell_h: 5,
            offset_x: 1,
            offset_y: 0,
            gap_x: 0,
            gap_y: 1,
            count: None,
        },
    );
    let record = env.run(recipe, &[a], BatchMode::Overwrite);
    assert_done(&record);
    assert_eq!(env.rows(record.id)[0].1, "saved");
    let want =
        regrid(json!({ "cellW": 6, "cellH": 5, "offsetX": 1, "offsetY": 0, "gapX": 0, "gapY": 1 }));
    assert_eq!(head(&env.lib, a).hash, hash_of(&render_png(&png, &want)));
    assert_consistent(&env.lib);
}

/// B9（終わりからの秒）：見出しの長さが上限しか分からない MP3 でも、終わりからの秒を結び付けられる（形を読めた段でストリーミングで数えた
/// 長さで。エディタがデコードした値の長さで結び付けるのと同じ値）。
#[test]
fn b9_an_end_anchored_time_binds_an_mp3_by_its_decoded_length() {
    let env = BatchEnv::new();
    let bytes = fixture("mp3-lame.mp3");
    let (a, _) = add_audio(&env.lib, &bytes, "mp3", "曲");
    let mut g = Graph::new_single();
    g.push_linear("audio.trim", 1, json!({ "start": 0, "end": null }), 0)
        .unwrap();
    g.outputs[0].format = FormatChoice::To {
        format: "wav".into(),
        options: json!({}),
    };
    let bind = Binding {
        node: NodeId(1),
        param: "end".into(),
        part: None,
        from: Source::Time {
            ms: 250,
            anchor: TimeAnchor::End,
        },
    };
    let recipe = env.recipe("終わりを切る", &g, vec![bind]);
    let record = env.run(recipe, &[a], BatchMode::Overwrite);
    assert_done(&record);
    let row = &env.rows(record.id)[0];
    assert_eq!(row.1, "saved", "{row:?}");
    // 結び付けた値は、元をデコードした長さで適用したものと同じ
    let runtime = env.engine.runtime().unwrap().clone();
    let limits = runtime.bulk(|e| e.limits().clone());
    let (value, _) = CodecSet::pinned()
        .decode(
            &mut std::io::Cursor::new(&bytes),
            "mp3",
            &Default::default(),
            &limits,
            &NoMonitor,
        )
        .unwrap();
    let stored = recipes::get(env.lib.db(), &runtime, recipe).unwrap().recipe;
    let shapes = std::collections::BTreeMap::from([(InputId(0), value.shape())]);
    let want = runtime
        .bulk(|e| e.instantiate(&Graph::new_single(), &stored, &shapes, &Facts::default()))
        .unwrap();
    let want: Json = serde_json::from_slice(&bound_json(&want.bound).unwrap()).unwrap();
    let rec = versions_of(&env.lib, a)[1].record().unwrap();
    assert_eq!(rec.batch.unwrap()["bound"], want);
    assert_consistent(&env.lib);
}

/// B6（書けない・読めない・合わない）：上書きでライターのない形式（SVG）は skipped（FormatUnavailable）で、別名なら PNG で書く。
/// 元をどの段も読めない（MP3 の内容が Layer II）なら、上書きでも別名でも failed（書けない形式とは数えず、代わりの形式で読み
/// 直さない）。画像のレシピを音声に適用すると skipped（NotApplicable）。
#[test]
fn b6_unwritable_unreadable_and_unfit_items() {
    let env = BatchEnv::new();
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="6"><rect width="8" height="6" fill="red"/></svg>"#;
    let (vector, _) = add_item(&env.lib, svg, "svg", "図");
    let (layer2, _) = add_audio(&env.lib, &fixture("mp2-layer2.mp3"), "mp3", "古い曲");
    let pinned = CodecSet::pinned();
    let (sound, _) = add_audio(
        &env.lib,
        &noise_file(&pinned, "wav", 2, 4_000, 3),
        "wav",
        "音",
    );
    let image = env.recipe("反転", &doc(&[flip("vertical")], None), Vec::new());
    let audio = env.recipe("下げる", &audio_doc(-3.0, None), Vec::new());
    let record = env.run(image, &[vector, sound], BatchMode::Overwrite);
    assert_done(&record);
    let codes: Vec<(String, Option<String>)> = env
        .rows(record.id)
        .into_iter()
        .map(|r| (r.1, r.2))
        .collect();
    assert_eq!(
        codes,
        vec![
            ("skipped".into(), Some("FormatUnavailable".into())),
            ("skipped".into(), Some("NotApplicable".into())),
        ]
    );
    let record = env.run(
        image,
        &[vector],
        BatchMode::SaveAs {
            name: super::batch::DEFAULT_SAVE_AS_NAME.into(),
        },
    );
    let row = &env.rows(record.id)[0];
    assert_eq!(row.1, "saved", "{row:?}");
    assert_eq!(head(&env.lib, row.4.unwrap()).ext, "png");
    for mode in [
        BatchMode::Overwrite,
        BatchMode::SaveAs {
            name: super::batch::DEFAULT_SAVE_AS_NAME.into(),
        },
    ] {
        let record = env.run(audio, &[layer2], mode.clone());
        let row = &env.rows(record.id)[0];
        assert_eq!(row.1, "failed", "{mode:?} {row:?}");
        assert_ne!(row.2.as_deref(), Some("FormatUnavailable"), "{mode:?}");
    }
    assert_consistent(&env.lib);
}

/// 上書きの出力が別のアイテムの今と同じ内容になる（見た目が同じ別のファイル）なら、土台の競合としてやり直さず existing にする
/// （バージョンを足さない）。
#[test]
fn an_overwrite_matching_another_item_is_existing() {
    let env = BatchEnv::new();
    let value = InputGen::PixelSprite {
        w: 24,
        h: 20,
        fmt: PixelFormat::Rgba8,
        seed: 1,
    }
    .generate()
    .unwrap();
    let (a, png) = env.png(1);
    let fast = CodecSet::pinned()
        .encode_bytes(&value, "png", &json!({ "compression": "fast" }), &NoMonitor)
        .unwrap()
        .0;
    assert_ne!(fast, png);
    let (b, _) = add_item(&env.lib, &fast, "png", "絵の写し");
    let recipe = env.recipe("反転", &doc(&[flip("vertical")], None), Vec::new());
    let record = env.run(recipe, &[a, b], BatchMode::Overwrite);
    assert_done(&record);
    let rows = env.rows(record.id);
    let mut states: Vec<(String, Option<String>)> =
        rows.iter().map(|r| (r.1.clone(), r.2.clone())).collect();
    states.sort();
    assert_eq!(
        states,
        vec![
            ("existing".into(), Some("Existing".into())),
            ("saved".into(), None),
        ],
        "{rows:?}"
    );
    assert_eq!(batch_versions(&env.lib, a) + batch_versions(&env.lib, b), 1);
    let log = std::fs::read_to_string(env.lib.layout().job_log_path(record.id)).unwrap();
    assert!(!log.contains("読み直してやり直します"), "{log}");
    assert_consistent(&env.lib);
}

/// ダミーの HEIC の読み取り側を包み、形・値を読むたびに、フラグ（decoding）の立っている一括の行の数を数える。
struct Watching {
    inner: Arc<FakePlatformDecoder>,
    lib: OnceLock<Arc<Library>>,
    seen: Mutex<Vec<i64>>,
}

impl Watching {
    fn look(&self) {
        if let Some(lib) = self.lib.get() {
            let n = count(lib, "SELECT count(*) FROM batch_items WHERE decoding = 1");
            self.seen.lock().unwrap().push(n);
        }
    }
}

impl Decoder for Watching {
    fn id(&self) -> &'static str {
        self.inner.id()
    }

    fn tier(&self) -> Tier {
        self.inner.tier()
    }

    fn reproducible(&self) -> bool {
        self.inner.reproducible()
    }

    fn env(&self) -> Option<CodecEnv> {
        self.inner.env()
    }

    fn can_decode(&self, format: &str) -> bool {
        self.inner.can_decode(format)
    }

    fn shape(
        &self,
        src: &mut dyn ReadSeek,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
    ) -> Result<Shape, EngineError> {
        self.look();
        self.inner.shape(src, format, opts, limits)
    }

    fn decode(
        &self,
        src: &mut dyn ReadSeek,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<kura_engine::Value, EngineError> {
        self.look();
        self.inner.decode(src, format, opts, limits, mon)
    }
}

/// B11（フラグを書く）：OS のデコーダで読む間は、一括の行の decoding が立っている（結び付けの形・保存の形・値のどの読みでも）。
/// 読み終えると外れる。
#[test]
fn b11_the_row_is_marked_while_the_os_decoder_reads() {
    let watching = Arc::new(Watching {
        inner: heic_decoder(false),
        lib: OnceLock::new(),
        seen: Mutex::new(Vec::new()),
    });
    let mut set = CodecSet::pinned();
    set.add_decoder(watching.clone()).unwrap();
    let env = BatchEnv::with(Some(Arc::new(Mutex::new(set))), None, true);
    let _ = watching.lib.set(env.lib.clone());
    let (a, _) = add_item(&env.lib, b"fake heic bytes", "heic", "写真");
    set_grid(
        &env.lib,
        a,
        crate::asset::GridSetting {
            cell_w: 4,
            cell_h: 4,
            offset_x: 0,
            offset_y: 0,
            gap_x: 0,
            gap_y: 0,
            count: None,
        },
    );
    let mut g =
        regrid(json!({ "cellW": 8, "cellH": 8, "offsetX": 0, "offsetY": 0, "gapX": 0, "gapY": 0 }));
    g.outputs[0].format = FormatChoice::To {
        format: "png".into(),
        options: json!({}),
    };
    let recipe = env.recipe("並べ直す", &g, vec![grid_binding()]);
    let record = env.run(recipe, &[a], BatchMode::Overwrite);
    assert_done(&record);
    assert_eq!(env.rows(record.id)[0].1, "saved");
    let seen = watching.seen.lock().unwrap().clone();
    assert!(seen.len() >= 3, "{seen:?}");
    assert!(seen.iter().all(|n| *n == 1), "{seen:?}");
    assert_eq!(
        count(
            &env.lib,
            "SELECT count(*) FROM batch_items WHERE decoding = 1"
        ),
        0
    );
    assert_consistent(&env.lib);
}

/// 投入するトランザクションの中で照合するレシピの変わり目：名前を変える・内容を差し替える・消すと、読んだときのものと違う。
#[test]
fn a_recipe_changed_after_reading_is_noticed() {
    let env = BatchEnv::with(None, None, false);
    let g = doc(&[flip("vertical")], None);
    let recipe = env.recipe("反転", &g, Vec::new());
    let runtime = env.engine.runtime().unwrap().clone();
    let read = || {
        let stored = recipes::get(env.lib.db(), &runtime, recipe).unwrap();
        let root = env.lib.db().read(|c| recipes::doc_root(c, recipe)).unwrap();
        (stored, root)
    };
    let unchanged = |stored: &recipes::StoredRecipe, root: &Digest| {
        env.lib
            .db()
            .read(|c| recipes::unchanged(c, recipe, stored, root))
    };
    let (stored, root) = read();
    assert!(unchanged(&stored, &root).unwrap());
    recipes::rename(env.lib.db(), recipe, "反転 2").unwrap();
    assert!(!unchanged(&stored, &root).unwrap());
    let (stored, root) = read();
    let other = doc(&[flip("horizontal")], None);
    let keep: Vec<NodeId> = other.nodes.iter().map(|n| n.id).collect();
    recipes::replace_from_editor(
        env.lib.db(),
        &runtime,
        recipe,
        EditorPick {
            graph: &other,
            keep: &keep,
            with_format: true,
            bindings: Vec::new(),
            pre_steps: Vec::new(),
        },
    )
    .unwrap();
    assert!(!unchanged(&stored, &root).unwrap());
    let (stored, root) = read();
    env.lib
        .db()
        .write(move |tx| recipes::delete(tx, recipe))
        .unwrap();
    assert!(matches!(
        unchanged(&stored, &root),
        Err(crate::CoreError::NotFound(_))
    ));
}

// ---- 段 5：事前チェック・結果・元に戻す（C1〜C5・U1〜U4・R1。docs/editing.md §14.2）----

/// 事前チェック（中止しない。進捗は 1 件ごとに呼ばれ、最後は (total, total)）。
fn precheck_of(
    env: &BatchEnv,
    source: RecipeSource,
    items: &[i64],
    mode: BatchMode,
    include_drafts: bool,
) -> Precheck {
    let canceled = AtomicBool::new(false);
    let calls = Mutex::new(Vec::new());
    let progress = |n: u64, total: u64| calls.lock().unwrap().push((n, total));
    let p = precheck(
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
    .unwrap();
    let calls = calls.into_inner().unwrap();
    assert_eq!(calls.len() as u64, p.total);
    if p.total > 0 {
        assert!(calls.contains(&(p.total, p.total)), "{calls:?}");
    }
    p
}

/// 事前チェックの見込み（アイテム → (状態, code)）。適用する見込みは「適用する」。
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

/// 一括の行（アイテム → (状態, code)）。バージョンを足した・同じ内容は「適用する」にまとめる。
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

/// アイテムに格子の設定（セル `cell` 四方）を置く。
fn grid_of(env: &BatchEnv, item: i64, cell: u32) {
    env.lib
        .db()
        .write(move |tx| {
            crate::asset::set_settings(
                tx,
                &[item],
                &crate::asset::SettingsPatch {
                    grid: Some(crate::asset::Change::Set(crate::asset::GridSetting {
                        cell_w: cell,
                        cell_h: cell,
                        offset_x: 0,
                        offset_y: 0,
                        gap_x: 0,
                        gap_y: 0,
                        count: None,
                    })),
                    ..Default::default()
                },
                1,
            )?;
            Ok(())
        })
        .unwrap();
}

/// 上書きの保存（ジョブを待つ）。
fn overwrite(env: &BatchEnv, item: i64, g: Graph) {
    let h = head(&env.lib, item);
    let job = super::save::start_save(
        env.lib.db(),
        &env.jobs,
        &super::save::SaveRequest {
            item_id: item,
            base: super::save::Base {
                hash: h.hash,
                version: h.version,
            },
            action: super::save::SaveAction::Overwrite { graph: g },
        },
    )
    .unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_done(&env.jobs.get(job).unwrap());
}

/// 下書きを置く（ヘッドを土台に）。
fn put_draft(env: &BatchEnv, item: i64) {
    let h = head(&env.lib, item);
    super::drafts::save(
        env.lib.db(),
        item,
        &doc(&[flip("horizontal")], None),
        super::save::Base {
            hash: h.hash,
            version: h.version,
        },
        None,
    )
    .unwrap();
}

fn trash(env: &BatchEnv, item: i64) {
    env.lib
        .db()
        .write(move |tx| {
            crate::items::trash(tx, &[item], 1)?;
            Ok(())
        })
        .unwrap();
}

fn undo_and_wait(env: &BatchEnv, of: i64) -> JobRecord {
    let job = start_undo(env.lib.db(), &env.jobs, &env.engine, of).unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    env.jobs.get(job).unwrap()
}

/// C1：事前チェックの見込みは、同じ要求で一括を適用した行と同じになる（状態・code・言葉。適用する・ゴミ箱・下書き・上書きで書けない
/// 形式（SVG）・別名なら代わりの形式（PNG）・画像のレシピを音声に（NotApplicable）・元を読めない（MP3 の内容が Layer II）・
/// 音声のレシピを画像に・種類を変える形式（元を読む前に NotApplicable））。ライブラリにない ID は別に返す。
#[test]
fn c1_the_precheck_predicts_the_rows() {
    let env = BatchEnv::new();
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="6"><rect width="8" height="6" fill="red"/></svg>"#;
    let (vector, _) = add_item(&env.lib, svg, "svg", "図");
    let (layer2, _) = add_audio(&env.lib, &fixture("mp2-layer2.mp3"), "mp3", "古い曲");
    let pinned = CodecSet::pinned();
    let (sound, _) = add_audio(
        &env.lib,
        &noise_file(&pinned, "wav", 2, 4_000, 3),
        "wav",
        "音",
    );
    let (plain, _) = env.png(1);
    let (trashed, _) = env.png(2);
    let (drafted, _) = env.png(3);
    trash(&env, trashed);
    put_draft(&env, drafted);
    let image = env.recipe("反転", &doc(&[flip("vertical")], None), Vec::new());
    let mirror = env.recipe("左右", &doc(&[flip("horizontal")], None), Vec::new());
    let audio = env.recipe("下げる", &audio_doc(-3.0, None), Vec::new());
    let webp = env.recipe(
        "WebP に",
        &doc(&[flip("vertical")], Some("webp")),
        Vec::new(),
    );
    // ライブラリにない ID は確認せず（一括も行を入れない）、別に返す
    let missing = 9_999_999;
    let ids = [plain, trashed, drafted, vector, sound, layer2, missing];
    let save_as = BatchMode::SaveAs {
        name: super::batch::DEFAULT_SAVE_AS_NAME.into(),
    };
    for (recipe, mode) in [
        (image, BatchMode::Overwrite),
        (mirror, save_as),
        (audio, BatchMode::Overwrite),
        // 種類を変える形式は、元を読む前に NotApplicable（読めない MP3 でも）
        (webp, BatchMode::Overwrite),
    ] {
        let p = precheck_of(
            &env,
            RecipeSource::Recipe(recipe),
            &ids,
            mode.clone(),
            false,
        );
        assert_eq!(p.total, ids.len() as u64 - 1);
        assert_eq!(p.missing, vec![missing]);
        let want = predicted(&p);
        let record = env.run(recipe, &ids, mode.clone());
        assert_done(&record);
        assert_eq!(outcomes(&env, record.id), want, "{mode:?} {p:#?}");
        // 理由の言葉も一括の行と同じ（群は言葉ごと）
        for g in &p.skips {
            let rows = super::batch::rows(
                env.lib.db(),
                record.id,
                Some(&g.state),
                Some(&g.code),
                0,
                100,
            )
            .unwrap();
            for row in rows.iter().filter(|r| g.items.contains(&r.item_id)) {
                assert_eq!(
                    row.message.as_deref(),
                    Some(g.message.as_str()),
                    "{mode:?} {}",
                    g.code
                );
            }
        }
        if matches!(mode, BatchMode::SaveAs { .. }) {
            // 別名は書けない形式を PNG で作る
            let fallback: Vec<&OutputGroup> = p.outputs.iter().filter(|g| g.fallback).collect();
            assert_eq!(fallback.len(), 1, "{p:#?}");
            assert_eq!(
                (fallback[0].format.as_str(), fallback[0].items.clone()),
                ("png", vec![vector])
            );
        }
    }
    assert_consistent(&env.lib);
}

/// C2：出力の形（元 24×20 → 4 倍の 96×80、例と変わる件数）、失うもの（JPEG は非可逆・透明。上書きで大きさが変わり格子の
/// 設定があれば素材の設定。別名は設定をコピーしないので出さない）、編集済みの文書の末尾に連結するもの、ディスクの目安（元の大きさ × 値の比 16、
/// 上書きはバージョン 1 以上の今のファイルが置き換わる）、メモリの見積もり。透明のある画像は JPEG に書けずに失敗する（描かないので
/// 「透明」は書けないかもしれないという見込み）。PNG なら適用すると見込みの大きさになる。
#[test]
fn c2_the_precheck_reports_shapes_losses_and_disk() {
    let env = BatchEnv::new();
    let (a, png_a) = env.png(1);
    let (b, png_b) = env.png(2);
    overwrite(&env, b, doc(&[flip("horizontal")], None));
    grid_of(&env, a, 4);
    let g = doc(
        &[(
            "image.resize",
            json!({ "width": { "scale": { "num": 4, "den": 1 } }, "height": "auto", "filter": "nearest" }),
        )],
        Some("jpeg"),
    );
    let recipe = env.recipe("4 倍の JPEG", &g, Vec::new());
    let p = precheck_of(
        &env,
        RecipeSource::Recipe(recipe),
        &[a, b],
        BatchMode::Overwrite,
        false,
    );
    assert_eq!(p.apply, vec![a, b]);
    assert!(p.skips.is_empty() && p.unchecked.is_empty(), "{p:#?}");
    assert_eq!(p.composed, vec![b]);
    assert_eq!(p.outputs.len(), 1);
    let out = &p.outputs[0];
    assert_eq!(
        (
            out.format.as_str(),
            out.fallback,
            out.items.clone(),
            out.resized
        ),
        ("jpeg", false, vec![a, b], 2)
    );
    assert_eq!(
        (out.examples[0].from, out.examples[0].to),
        (
            ShapeInfo::Image {
                w: Some(24),
                h: Some(20),
                frames: None
            },
            ShapeInfo::Image {
                w: Some(96),
                h: Some(80),
                frames: None
            }
        )
    );
    let losses: Vec<(Loss, String, Vec<i64>)> = p
        .losses
        .iter()
        .map(|l| (l.loss, l.format.clone(), l.items.clone()))
        .collect();
    assert_eq!(
        losses,
        vec![
            (Loss::Lossy, "jpeg".into(), vec![a, b]),
            (Loss::Alpha, "jpeg".into(), vec![a, b]),
            (Loss::Settings, String::new(), vec![a]),
        ]
    );
    assert_eq!(
        p.disk.new_bytes,
        (png_a.len() + png_b.len()) as u64 * 16,
        "{p:#?}"
    );
    let current_b = versions_of(&env.lib, b)[1].size_bytes as u64;
    assert_eq!(p.disk.replaced_bytes, current_b);
    assert!(p.memory_peak > 0 && p.memory_peak <= p.memory_budget);
    // 別名：素材の設定はコピーしない・置き換えない
    let p = precheck_of(
        &env,
        RecipeSource::Recipe(recipe),
        &[a, b],
        BatchMode::SaveAs {
            name: super::batch::DEFAULT_SAVE_AS_NAME.into(),
        },
        false,
    );
    assert!(p.losses.iter().all(|l| l.loss != Loss::Settings), "{p:#?}");
    assert_eq!(p.disk.replaced_bytes, 0);
    // 透明のあるドット絵は JPEG に書けずに失敗する（失うものの「透明」）。PNG なら適用すると見込みの大きさになる
    let record = env.run(recipe, &[a], BatchMode::Overwrite);
    assert_eq!(
        outcomes(&env, record.id)[&a],
        ("failed".into(), Some("Unsupported".into()))
    );
    let mut g = g;
    g.outputs[0].format = FormatChoice::Keep;
    let png = env.recipe("4 倍", &g, Vec::new());
    let record = env.run(png, &[a], BatchMode::Overwrite);
    assert_eq!(env.rows(record.id)[0].1, "saved");
    let size: (i64, i64) = env
        .lib
        .db()
        .read(|c| {
            Ok(
                c.query_row("SELECT width, height FROM items WHERE id = ?1", [a], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?,
            )
        })
        .unwrap();
    assert_eq!(size, (96, 80));
    // パレットの透明（Indexed8。0 番の色が透明）も「透明」として出し、JPEG に書けずに失敗する
    let indexed = InputGen::PixelSprite {
        w: 24,
        h: 20,
        fmt: PixelFormat::Indexed8,
        seed: 3,
    }
    .generate()
    .unwrap();
    let pal_png = CodecSet::pinned()
        .encode_bytes(&indexed, "png", &json!({}), &NoMonitor)
        .unwrap()
        .0;
    let (pal, _) = add_item(&env.lib, &pal_png, "png", "パレットの絵");
    let p = precheck_of(
        &env,
        RecipeSource::Recipe(recipe),
        &[pal],
        BatchMode::Overwrite,
        false,
    );
    assert!(
        p.losses
            .iter()
            .any(|l| l.loss == Loss::Alpha && l.items == vec![pal]),
        "{p:#?}"
    );
    let record = env.run(recipe, &[pal], BatchMode::Overwrite);
    assert_eq!(
        outcomes(&env, record.id)[&pal],
        ("failed".into(), Some("Unsupported".into()))
    );
    assert_consistent(&env.lib);
}

/// C3：結び付け。値のないアイテムは一括と同じ理由でスキップする見込みにし、読む値の例を出す。終わりからの秒で長さが見出しで決まらない
/// MP3 は「確認できなかった」（NoLength）にして適用する件数に含める（適用するとバージョンができる）。
#[test]
fn c3_bindings_in_the_precheck() {
    let env = BatchEnv::new();
    let mut g = Graph::new_single();
    g.push_linear(
        "sprite.split_grid",
        1,
        json!({ "grid": { "cellW": 8, "cellH": 8, "offsetX": 0, "offsetY": 0, "gapX": 0, "gapY": 0 },
                "durationMs": 100, "skipEmpty": false }),
        0,
    )
    .unwrap();
    g.push_linear(
        "sprite.pack_grid",
        1,
        json!({ "columns": 1, "gapX": 0, "gapY": 0, "fill": null }),
        0,
    )
    .unwrap();
    let bind = Binding {
        node: NodeId(1),
        param: "grid".into(),
        part: None,
        from: Source::Setting {
            key: SettingKey::Grid,
        },
    };
    let recipe = env.recipe("並べ直す", &g, vec![bind]);
    let (with, _) = env.png(7);
    let (without, _) = env.png(8);
    grid_of(&env, with, 4);
    let p = precheck_of(
        &env,
        RecipeSource::Recipe(recipe),
        &[with, without],
        BatchMode::Overwrite,
        false,
    );
    assert_eq!(p.apply, vec![with]);
    assert_eq!(p.skips.len(), 1, "{p:#?}");
    assert_eq!(
        (
            p.skips[0].state.as_str(),
            p.skips[0].code.as_str(),
            p.skips[0].items.clone()
        ),
        ("skipped", "NotApplicable", vec![without])
    );
    assert_eq!(p.bound.len(), 1);
    assert_eq!(p.bound[0].item_id, with);
    assert!(
        p.bound[0].bound.to_string().contains("grid"),
        "{:?}",
        p.bound
    );
    let message = p.skips[0].message.clone();
    let record = env.run(recipe, &[with, without], BatchMode::Overwrite);
    let rows = super::batch::rows(env.lib.db(), record.id, Some("skipped"), None, 0, 10).unwrap();
    assert_eq!(rows[0].message.as_deref(), Some(message.as_str()));
    // 終わりからの秒（MP3）
    let (song, _) = add_audio(&env.lib, &fixture("mp3-lame.mp3"), "mp3", "曲");
    let mut g = Graph::new_single();
    g.push_linear("audio.trim", 1, json!({ "start": 0, "end": null }), 0)
        .unwrap();
    g.outputs[0].format = FormatChoice::To {
        format: "wav".into(),
        options: json!({}),
    };
    let bind = Binding {
        node: NodeId(1),
        param: "end".into(),
        part: None,
        from: Source::Time {
            ms: 250,
            anchor: TimeAnchor::End,
        },
    };
    let trim = env.recipe("終わりを切る", &g, vec![bind]);
    let p = precheck_of(
        &env,
        RecipeSource::Recipe(trim),
        &[song],
        BatchMode::Overwrite,
        false,
    );
    assert_eq!(p.apply, vec![song]);
    assert_eq!(p.unchecked.len(), 1);
    assert_eq!(
        (p.unchecked[0].code.as_str(), p.unchecked[0].items.clone()),
        ("NoLength", vec![song])
    );
    let record = env.run(trim, &[song], BatchMode::Overwrite);
    assert_eq!(env.rows(record.id)[0].1, "saved");
    // 出力が「元と同じ」（MP3）で、MP3 のライターがない（ffmpeg がない）：終わりからの秒でもライターは見出しの上限の長さで確認し、
    // 上書きは FormatUnavailable、別名は代わりの形式（Ogg Vorbis）で適用する見込み。どちらも一括の行と同じ
    let (song2, _) = add_audio(&env.lib, &fixture("mp3-lame.mp3"), "mp3", "曲 2");
    let mut keep = g.clone();
    keep.outputs[0].format = FormatChoice::Keep;
    let bind = Binding {
        node: NodeId(1),
        param: "end".into(),
        part: None,
        from: Source::Time {
            ms: 250,
            anchor: TimeAnchor::End,
        },
    };
    let trim_keep = env.recipe("終わりを切る（元と同じ）", &keep, vec![bind]);
    let p = precheck_of(
        &env,
        RecipeSource::Recipe(trim_keep),
        &[song2],
        BatchMode::Overwrite,
        false,
    );
    assert!(p.apply.is_empty(), "{p:#?}");
    assert_eq!(p.skips[0].code, "FormatUnavailable");
    let record = env.run(trim_keep, &[song2], BatchMode::Overwrite);
    assert_eq!(outcomes(&env, record.id), predicted(&p));
    let save_as = BatchMode::SaveAs {
        name: super::batch::DEFAULT_SAVE_AS_NAME.into(),
    };
    let p = precheck_of(
        &env,
        RecipeSource::Recipe(trim_keep),
        &[song2],
        save_as.clone(),
        false,
    );
    assert_eq!(p.apply, vec![song2]);
    assert_eq!(p.unchecked[0].code, "NoLength");
    assert_eq!(
        (p.outputs[0].format.as_str(), p.outputs[0].fallback),
        ("ogg", true)
    );
    let record = env.run(trim_keep, &[song2], save_as);
    assert_eq!(outcomes(&env, record.id), predicted(&p));
    assert_consistent(&env.lib);
}

/// C4：事前チェックは中止できる（始める前・途中）。別名の名前の型が空・元に戻した一括のコピーは Invalid。
#[test]
fn c4_the_precheck_can_be_canceled() {
    let env = BatchEnv::new();
    let recipe = env.recipe("反転", &doc(&[flip("vertical")], None), Vec::new());
    let ids: Vec<i64> = (1..=30).map(|k| env.png(k).0).collect();
    let req = |mode: BatchMode| BatchRequest {
        source: RecipeSource::Recipe(recipe),
        items: ids.clone(),
        mode,
        include_drafts: false,
    };
    let canceled = AtomicBool::new(true);
    let progress = |_: u64, _: u64| {};
    let got = precheck(
        &env.lib,
        &env.engine,
        &req(BatchMode::Overwrite),
        &PrecheckCx {
            canceled: &canceled,
            progress: &progress,
        },
    );
    assert!(matches!(got, Err(crate::CoreError::Canceled)), "{got:?}");
    let canceled = AtomicBool::new(false);
    let calls = AtomicUsize::new(0);
    let progress = |n: u64, _: u64| {
        calls.fetch_add(1, Ordering::SeqCst);
        if n >= 2 {
            canceled.store(true, Ordering::SeqCst);
        }
    };
    let got = precheck(
        &env.lib,
        &env.engine,
        &req(BatchMode::Overwrite),
        &PrecheckCx {
            canceled: &canceled,
            progress: &progress,
        },
    );
    assert!(matches!(got, Err(crate::CoreError::Canceled)), "{got:?}");
    // 途中で止まる（ワーカーが持っていた範囲だけ確認し終えて、残りは見ない）
    let k = env.engine.runtime().unwrap().bulk_threads();
    let checked = calls.load(Ordering::SeqCst);
    assert!(
        checked <= 2 + k && checked < ids.len(),
        "{checked} 件確認した"
    );
    let canceled = AtomicBool::new(false);
    let progress = |_: u64, _: u64| {};
    let got = precheck(
        &env.lib,
        &env.engine,
        &req(BatchMode::SaveAs { name: "  ".into() }),
        &PrecheckCx {
            canceled: &canceled,
            progress: &progress,
        },
    );
    assert!(matches!(got, Err(crate::CoreError::Invalid(_))), "{got:?}");
    let record = env.run(recipe, &ids[..1], BatchMode::Overwrite);
    let undo = undo_and_wait(&env, record.id);
    assert_done(&undo);
    let got = precheck(
        &env.lib,
        &env.engine,
        &BatchRequest {
            source: RecipeSource::Job(undo.id),
            ..req(BatchMode::Overwrite)
        },
        &PrecheckCx {
            canceled: &canceled,
            progress: &progress,
        },
    );
    assert!(matches!(got, Err(crate::CoreError::Invalid(_))), "{got:?}");
    assert_consistent(&env.lib);
}

/// C5：［やり直す］は一括のコピーで適用する（レシピを消したあとも、その一括と同じ文書で該当する）。元に戻した一括のコピーは Invalid。
#[test]
fn c5_retrying_uses_the_copy_of_the_batch() {
    let env = BatchEnv::new();
    let g = doc(&[flip("vertical")], None);
    let recipe = env.recipe("反転", &g, Vec::new());
    let (a, _) = env.png(1);
    let (b, png_b) = env.png(2);
    trash(&env, b);
    let record = env.run(recipe, &[a, b], BatchMode::Overwrite);
    assert_eq!(
        outcomes(&env, record.id)[&b],
        ("skipped".into(), Some("Trashed".into()))
    );
    env.lib
        .db()
        .write(move |tx| {
            recipes::delete(tx, recipe)?;
            crate::items::restore(tx, &[b], 2)?;
            Ok(())
        })
        .unwrap();
    let p = precheck_of(
        &env,
        RecipeSource::Job(record.id),
        &[b],
        BatchMode::Overwrite,
        false,
    );
    assert_eq!(p.apply, vec![b]);
    let retry = start_batch(
        env.lib.db(),
        &env.jobs,
        &env.engine,
        &BatchRequest {
            source: RecipeSource::Job(record.id),
            items: vec![b],
            mode: BatchMode::Overwrite,
            include_drafts: false,
        },
    )
    .unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_done(&env.jobs.get(retry).unwrap());
    assert_eq!(head(&env.lib, b).hash, hash_of(&render_png(&png_b, &g)));
    let rec = versions_of(&env.lib, b)[1].record().unwrap();
    assert_eq!(rec.batch.unwrap()["recipe"]["name"], "反転");
    // 元に戻した一括のコピーはやり直せない
    let undo = undo_and_wait(&env, retry);
    let got = start_batch(
        env.lib.db(),
        &env.jobs,
        &env.engine,
        &BatchRequest {
            source: RecipeSource::Job(undo.id),
            items: vec![a],
            mode: BatchMode::Overwrite,
            include_drafts: false,
        },
    );
    assert!(matches!(got, Err(crate::CoreError::Invalid(_))), "{got:?}");
    assert_consistent(&env.lib);
}

/// U1：上書きの一括処理を元に戻すと、一括処理の前のバージョン（バージョン 0 と、編集済みならバージョン 1）の内容に戻る（バージョン kind = revert・revert_to・行の
/// version_id が戻したバージョン）。一括のあとに保存したアイテムは Changed、下書きのあるアイテムは Draft でスキップする。結果に戻した一括が
/// 載り、戻す一括そのものは戻せず、戻し終えたものは次の［元に戻す…］に入らない。
#[test]
fn u1_undoing_an_overwrite_batch_restores_the_previous_versions() {
    let env = BatchEnv::new();
    let (a, png_a) = env.png(1);
    let (b, _) = env.png(2);
    let (c, _) = env.png(3);
    let (d, png_d) = env.png(4);
    let h1 = doc(&[flip("horizontal")], None);
    overwrite(&env, d, h1.clone());
    let recipe = env.recipe("反転", &doc(&[flip("vertical")], None), Vec::new());
    let record = env.run(recipe, &[a, b, c, d], BatchMode::Overwrite);
    assert_done(&record);
    overwrite(&env, b, doc(&[flip("horizontal")], None));
    put_draft(&env, c);
    let undo = undo_and_wait(&env, record.id);
    assert_done(&undo);
    let got: Vec<(i64, String, Option<String>)> = env
        .rows(undo.id)
        .into_iter()
        .map(|r| (r.0, r.1, r.2))
        .collect();
    assert_eq!(
        got,
        vec![
            (a, "saved".into(), None),
            (b, "skipped".into(), Some("Changed".into())),
            (c, "skipped".into(), Some("Draft".into())),
            (d, "saved".into(), None),
        ]
    );
    assert_eq!(head(&env.lib, a).hash, hash_of(&png_a));
    assert_eq!(head(&env.lib, d).hash, hash_of(&render_png(&png_d, &h1)));
    let va = versions_of(&env.lib, a);
    assert_eq!(
        (va[2].kind.as_str(), va[2].revert_to, va[2].job_id),
        ("revert", Some(0), None)
    );
    assert_eq!(env.rows(undo.id)[0].3, Some(va[2].id));
    let vd = versions_of(&env.lib, d);
    assert_eq!((vd[3].kind.as_str(), vd[3].revert_to), ("revert", Some(1)));
    // 結果：戻した一括と、まだ戻していない件数（b・c）
    let result = super::batch::result(env.lib.db(), record.id).unwrap();
    assert_eq!(result.undo.by, vec![undo.id]);
    assert_eq!(result.undo.available, 2);
    let back = super::batch::result(env.lib.db(), undo.id).unwrap();
    assert_eq!(
        back.action,
        BatchAction::Undo {
            of: record.id,
            save_as: false,
            merge: false
        }
    );
    assert_eq!(back.undo.available, 0);
    // 戻す一括は戻せない。もう一度戻すと、戻し終えた a・d は入らない
    assert!(matches!(
        start_undo(env.lib.db(), &env.jobs, &env.engine, undo.id),
        Err(crate::CoreError::Invalid(_))
    ));
    super::drafts::discard(env.lib.db(), c).unwrap();
    let again = undo_and_wait(&env, record.id);
    let items: Vec<i64> = env.rows(again.id).into_iter().map(|r| r.0).collect();
    assert_eq!(items, vec![b, c]);
    assert_eq!(env.rows(again.id)[1].1, "saved");
    assert_consistent(&env.lib);
}

/// U2：別名の一括処理を元に戻すと、作ったアイテムのうち未編集のものをゴミ箱へ入れる（元は変えない）。作ったあとに保存したものは
/// Changed。
#[test]
fn u2_undoing_a_save_as_batch_trashes_the_copies() {
    let env = BatchEnv::new();
    let (a, _) = env.png(1);
    let (b, _) = env.png(2);
    let recipe = env.recipe("反転", &doc(&[flip("vertical")], None), Vec::new());
    let record = env.run(
        recipe,
        &[a, b],
        BatchMode::SaveAs {
            name: super::batch::DEFAULT_SAVE_AS_NAME.into(),
        },
    );
    assert_done(&record);
    let result = super::batch::result(env.lib.db(), record.id).unwrap();
    assert_eq!(result.created.len(), 2);
    let (ca, cb) = (result.created[0], result.created[1]);
    overwrite(&env, cb, doc(&[flip("horizontal")], None));
    let undo = undo_and_wait(&env, record.id);
    assert_done(&undo);
    let got: Vec<(i64, String, Option<String>)> = env
        .rows(undo.id)
        .into_iter()
        .map(|r| (r.0, r.1, r.2))
        .collect();
    assert_eq!(
        got,
        vec![
            (ca, "saved".into(), None),
            (cb, "skipped".into(), Some("Changed".into())),
        ]
    );
    assert!(head(&env.lib, ca).trashed);
    assert!(!head(&env.lib, cb).trashed);
    for item in [a, b] {
        assert!(!head(&env.lib, item).trashed);
        assert!(versions_of(&env.lib, item).is_empty(), "元は変えない");
    }
    assert_consistent(&env.lib);
}

/// U3：元に戻すのは一括が終わってから（待ちのままなら Busy）。ないジョブは NotFound。
#[test]
fn u3_undo_waits_for_the_batch_to_finish() {
    let env = BatchEnv::with(None, None, false);
    let recipe = env.recipe("反転", &doc(&[flip("vertical")], None), Vec::new());
    let (a, _) = env.png(1);
    let job = env.start(recipe, &[a], BatchMode::Overwrite, false);
    assert!(matches!(
        start_undo(env.lib.db(), &env.jobs, &env.engine, job),
        Err(crate::CoreError::Busy(_))
    ));
    assert!(matches!(
        start_undo(env.lib.db(), &env.jobs, &env.engine, job + 100),
        Err(crate::CoreError::NotFound(_))
    ));
    env.jobs.start().unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    let undo = undo_and_wait(&env, job);
    assert_done(&undo);
    assert_eq!(env.rows(undo.id)[0].1, "saved");
    assert_consistent(&env.lib);
}

/// U4：戻す先のバージョンのファイルが GC で消えていても、文書と入力の記録から作り直して戻す（同じバイト列）。
#[test]
fn u4_undo_rebuilds_a_collected_version() {
    let env = BatchEnv::new();
    let (a, png) = env.png(5);
    let h1 = doc(&[flip("horizontal")], None);
    overwrite(&env, a, h1.clone());
    let v1 = versions_of(&env.lib, a)[1].clone();
    let path1 = env.lib.layout().content_path(&v1.output_hash, "png");
    let recipe = env.recipe("反転", &doc(&[flip("vertical")], None), Vec::new());
    let record = env.run(recipe, &[a], BatchMode::Overwrite);
    assert_done(&record);
    env.gc();
    assert!(!path1.exists(), "バージョン 1 のファイルは片付けた");
    let undo = undo_and_wait(&env, record.id);
    assert_done(&undo);
    assert_eq!(env.rows(undo.id)[0].1, "saved");
    assert_eq!(head(&env.lib, a).hash, v1.output_hash);
    assert_eq!(std::fs::read(&path1).unwrap(), render_png(&png, &h1));
    let v3 = versions_of(&env.lib, a)[3].clone();
    assert_eq!((v3.kind.as_str(), v3.revert_to), ("revert", Some(1)));
    assert_eq!(v3.record().unwrap().revert.map(|r| r.rebuilt), Some(true));
    assert_consistent(&env.lib);
}

/// R1：結果は状態と理由ごとの群（状態の並び、アイテムは行の順）と、1 件ずつの行（状態・理由で絞り、ずらして取る）。
#[test]
fn r1_results_group_rows_by_state_and_code() {
    let env = BatchEnv::new();
    let recipe = env.recipe("反転", &doc(&[flip("vertical")], None), Vec::new());
    let (a, _) = env.png(1);
    let (t, _) = env.png(2);
    let (b, _) = env.png(3);
    trash(&env, t);
    // スキップした行を先に置いても、群は状態の並び（適用した → スキップした）
    let record = env.run(recipe, &[t, a, b], BatchMode::Overwrite);
    let result = super::batch::result(env.lib.db(), record.id).unwrap();
    assert_eq!(result.state, JobState::Done);
    assert_eq!(result.action, BatchAction::Overwrite);
    assert_eq!(result.recipe.as_deref(), Some("反転"));
    assert_eq!(result.total, 3);
    let groups: Vec<(String, Option<String>, Vec<i64>)> = result
        .groups
        .iter()
        .map(|g| (g.state.clone(), g.code.clone(), g.items.clone()))
        .collect();
    assert_eq!(
        groups,
        vec![
            ("saved".into(), None, vec![a, b]),
            ("skipped".into(), Some("Trashed".into()), vec![t]),
        ]
    );
    assert!(result.created.is_empty());
    assert_eq!(result.undo.available, 2);
    let skipped = super::batch::rows(
        env.lib.db(),
        record.id,
        Some("skipped"),
        Some("Trashed"),
        0,
        10,
    )
    .unwrap();
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].item_id, t);
    assert!(skipped[0].message.is_some());
    let second = super::batch::rows(env.lib.db(), record.id, None, None, 1, 1).unwrap();
    assert_eq!((second.len(), second[0].ord, second[0].item_id), (1, 1, a));
    assert!(matches!(
        super::batch::result(env.lib.db(), record.id + 100),
        Err(crate::CoreError::NotFound(_))
    ));
}

/// 動いている戻す一括を、アイテム `target` の直前（スキップする規則を見たあと）で止める割り込み（一時停止か中止）。
type StopSlot = Arc<Mutex<Option<(Weak<JobManager>, i64, bool)>>>;

fn stop_env(slot: &StopSlot) -> BatchEnv {
    let slot = slot.clone();
    BatchEnv::build(
        None,
        None,
        true,
        Hooks {
            prepare: Some(Arc::new(move |lib: &Library, item| {
                let hit = {
                    let mut s = slot.lock().unwrap();
                    match s.as_ref() {
                        Some((_, target, _)) if *target == item => s.take(),
                        _ => None,
                    }
                };
                if let Some((jobs, _, cancel)) = hit
                    && let Some(jobs) = jobs.upgrade()
                {
                    let job: i64 = lib
                        .db()
                        .read(|c| {
                            Ok(c.query_row(
                                "SELECT id FROM jobs WHERE kind = 'batch' AND state = 'running'",
                                [],
                                |r| r.get(0),
                            )?)
                        })
                        .unwrap();
                    if cancel {
                        jobs.cancel(job).unwrap();
                    } else {
                        jobs.pause(job).unwrap();
                    }
                }
            })),
            ..Hooks::default()
        },
    )
}

/// 戻したバージョン（kind = revert）の数。
fn reverts(lib: &Library, item: i64) -> usize {
    versions_of(lib, item)
        .iter()
        .filter(|v| v.kind.as_str() == "revert")
        .count()
}

/// U5：動いている戻す一括（ワーカーがそのままコミットする経路）を一時停止すると、済んだ行は戻したバージョンがちょうど 1 つ、残りは pending で
/// バージョンはなく、再開すると残りだけを戻す。中止すると、済んだ行は残り、残りは canceled でバージョンはない。
#[test]
fn u5_pausing_and_canceling_a_running_undo_keeps_each_row_once() {
    for cancel in [false, true] {
        let slot: StopSlot = Arc::default();
        let env = stop_env(&slot);
        let recipe = env.recipe("反転", &doc(&[flip("vertical")], None), Vec::new());
        let ids: Vec<i64> = (1..=8).map(|k| env.png(k).0).collect();
        let record = env.run(recipe, &ids, BatchMode::Overwrite);
        assert_done(&record);
        *slot.lock().unwrap() = Some((Arc::downgrade(&env.jobs), ids[3], cancel));
        let undo = start_undo(env.lib.db(), &env.jobs, &env.engine, record.id).unwrap();
        assert!(env.jobs.wait_idle(WAIT));
        let state = env.jobs.get(undo).unwrap().state;
        let rows = env.rows(undo);
        let stopped = if cancel { "canceled" } else { "pending" };
        assert_eq!(
            state,
            if cancel {
                JobState::Canceled
            } else {
                JobState::Paused
            }
        );
        assert!(rows.iter().any(|r| r.1 == stopped), "{rows:?}");
        for r in &rows {
            match r.1.as_str() {
                "saved" => assert_eq!(reverts(&env.lib, r.0), 1, "{r:?}"),
                s if s == stopped => assert_eq!(reverts(&env.lib, r.0), 0, "{r:?}"),
                other => panic!("{other} {r:?}"),
            }
        }
        if !cancel {
            env.jobs.resume(undo).unwrap();
            assert!(env.jobs.wait_idle(WAIT));
            assert_done(&env.jobs.get(undo).unwrap());
            for r in env.rows(undo) {
                assert_eq!(r.1, "saved");
                assert_eq!(reverts(&env.lib, r.0), 1, "{r:?}");
            }
        }
        assert_consistent(&env.lib);
    }
}

/// U6：戻す一括の作り直し（戻す先のバージョンのファイルを GC で片付けた音声。元は直接読めない FLAC なので作業用の PCM で読む）を
/// 一時停止すると作業用の PCM を残し、一時停止のまま中止すると捨てる（一括・保存のジョブと同じ）。
#[test]
fn u6_a_paused_undo_rebuild_keeps_its_work_pcm_until_canceled() {
    use super::save::Stage;
    use std::sync::mpsc;
    let (reached_tx, reached_rx) = mpsc::channel::<()>();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let armed = Arc::new(AtomicBool::new(false));
    let hook: super::save::Hook = {
        let armed = armed.clone();
        let (reached, go) = (Mutex::new(reached_tx), Mutex::new(go_rx));
        Arc::new(move |stage| {
            if stage == Stage::Written && armed.swap(false, Ordering::SeqCst) {
                reached.lock().unwrap().send(()).unwrap();
                let _ = go.lock().unwrap().recv();
            }
        })
    };
    let env = BatchEnv::build(
        None,
        None,
        true,
        Hooks {
            save: Some(hook),
            ..Hooks::default()
        },
    );
    let flac = noise_file(&CodecSet::pinned(), "flac", 2, 9_000, 7);
    let (item, _) = add_audio(&env.lib, &flac, "flac", "音");
    overwrite(&env, item, audio_doc(-3.0, Some("wav")));
    let recipe = env.recipe("下げる", &audio_doc(-1.0, None), Vec::new());
    let record = env.run(recipe, &[item], BatchMode::Overwrite);
    assert_done(&record);
    assert_eq!(env.rows(record.id)[0].1, "saved");
    env.gc();
    assert_eq!(
        versions_of(&env.lib, item)[1].file_state,
        super::versions::FileState::Released
    );
    assert_eq!(env.engine.work_pcm().usage(), (0, 0));
    armed.store(true, Ordering::SeqCst);
    let undo = start_undo(env.lib.db(), &env.jobs, &env.engine, record.id).unwrap();
    reached_rx
        .recv_timeout(4 * WAIT)
        .expect("作り直しのゲートに来ない");
    env.jobs.pause(undo).unwrap();
    go_tx.send(()).unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_eq!(env.jobs.get(undo).unwrap().state, JobState::Paused);
    assert_eq!(env.rows(undo)[0].1, "pending");
    assert_eq!(env.engine.work_pcm().usage().0, 1, "一時停止は残す");
    env.jobs.cancel(undo).unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_eq!(env.jobs.get(undo).unwrap().state, JobState::Canceled);
    assert_eq!(
        env.engine.work_pcm().usage(),
        (0, 0),
        "中止したら作業用の PCM を捨てる"
    );
    assert_eq!(reverts(&env.lib, item), 0);
    assert_consistent(&env.lib);
}

/// U7：戻す一括の作り直しの経路（戻す先のバージョンのファイルを GC で片付けた）で、n 件コミットしたあとに強制終了しても（予告のあと・
/// 置いたあと・コミットのあと）、開き直すと残りから続け、どのアイテムも戻したバージョンはちょうど 1 つで、一括の前の内容に戻る。
#[test]
fn u7_a_crash_while_undoing_redoes_only_unfinished_rows() {
    for at in [Fault::AfterAnnounce, Fault::AfterPlace, Fault::AfterCommit] {
        let armed = Arc::new(AtomicBool::new(false));
        let env = BatchEnv::build(
            None,
            Some((1, at)),
            true,
            Hooks {
                crash_armed: Some(armed.clone()),
                ..Hooks::default()
            },
        );
        let h1 = doc(&[flip("horizontal")], None);
        let items: Vec<(i64, Vec<u8>)> = (1..=4).map(|k| env.png(k)).collect();
        for (id, _) in &items {
            overwrite(&env, *id, h1.clone());
        }
        let recipe = env.recipe("反転", &doc(&[flip("vertical")], None), Vec::new());
        let ids: Vec<i64> = items.iter().map(|(id, _)| *id).collect();
        let record = env.run(recipe, &ids, BatchMode::Overwrite);
        assert_done(&record);
        env.gc();
        armed.store(true, Ordering::SeqCst);
        let undo = start_undo(env.lib.db(), &env.jobs, &env.engine, record.id).unwrap();
        assert!(env.jobs.wait_idle(WAIT));
        assert_eq!(
            env.jobs.get(undo).unwrap().state,
            JobState::Failed,
            "{at:?}"
        );
        let (dir, session) = reopen(env, undo);
        let lib = session.library();
        assert_done(&session.jobs().get(undo).unwrap());
        for row in rows_of(lib, undo) {
            assert_eq!(row.1, "saved", "{at:?}");
            assert_eq!(reverts(lib, row.0), 1, "{at:?} アイテム {}", row.0);
        }
        for (id, png) in &items {
            assert_eq!(
                head(lib, *id).hash,
                hash_of(&render_png(png, &h1)),
                "{at:?}"
            );
        }
        assert_consistent(lib);
        drop(session);
        drop(dir);
    }
}

/// U8：同じ一括を戻す一括が終わっていなければ、新しく戻す・戻す一括のやり直し・元の一括のやり直しはどれも Busy で、やり直しを
/// 拒否したら状態を戻さない。戻す一括が終われば、やり直せる。
#[test]
fn u8_undo_and_retry_do_not_overlap() {
    let env = BatchEnv::new();
    let recipe = env.recipe("反転", &doc(&[flip("vertical")], None), Vec::new());
    let ids: Vec<i64> = (1..=2).map(|k| env.png(k).0).collect();
    let record = env.run(recipe, &ids, BatchMode::Overwrite);
    assert_done(&record);
    let u1 = undo_and_wait(&env, record.id);
    assert_done(&u1);
    let of = record.id;
    let other = env
        .lib
        .db()
        .write(move |tx| {
            tx.execute(
                "INSERT INTO jobs (kind, state, input_json, created_at) VALUES ('batch', 'paused', ?1, 1)",
                [format!(
                    r#"{{"v":1,"mode":{{"type":"undo","of":{of},"saveAs":false}},"includeDrafts":false}}"#
                )],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .unwrap();
    assert!(matches!(
        start_undo(env.lib.db(), &env.jobs, &env.engine, record.id),
        Err(crate::CoreError::Busy(_))
    ));
    let (u1_id, batch_id) = (u1.id, record.id);
    env.lib
        .db()
        .write(move |tx| {
            tx.execute(
                "UPDATE jobs SET state = 'failed' WHERE id IN (?1, ?2)",
                params![u1_id, batch_id],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        env.jobs.retry(u1.id),
        Err(crate::CoreError::Busy(_))
    ));
    assert!(matches!(
        env.jobs.retry(record.id),
        Err(crate::CoreError::Busy(_))
    ));
    assert_eq!(env.jobs.get(u1.id).unwrap().state, JobState::Failed);
    assert_eq!(env.jobs.get(record.id).unwrap().state, JobState::Failed);
    env.lib
        .db()
        .write(move |tx| {
            tx.execute("UPDATE jobs SET state = 'canceled' WHERE id = ?1", [other])?;
            Ok(())
        })
        .unwrap();
    env.jobs.retry(u1.id).unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_done(&env.jobs.get(u1.id).unwrap());
    assert_consistent(&env.lib);
}

// ---- 段 6：N → 1（スプライトシート。M1〜M4。docs/editing.md §14.2「N → 1」）----

fn merge_req(
    items: &[i64],
    sheet: kura_engine::selection::SheetParams,
) -> super::batch::MergeRequest {
    super::batch::MergeRequest {
        items: items.to_vec(),
        name: super::batch::DEFAULT_SHEET_NAME.into(),
        sheet,
    }
}

fn run_merge(env: &BatchEnv, req: &super::batch::MergeRequest) -> JobRecord {
    let job = super::batch::start_merge(&env.jobs, req).unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    env.jobs.get(job).unwrap()
}

/// 単色の PNG を足す。
fn solid_png(env: &BatchEnv, w: u32, h: u32, rgba: [u8; 4], title: &str) -> i64 {
    let px = kura_engine::value::Raster::filled(w, h, PixelFormat::Rgba8, None, &rgba).unwrap();
    let value = kura_engine::Value::Image(Arc::new(kura_engine::value::Image {
        px,
        meta: Default::default(),
    }));
    let bytes = CodecSet::pinned()
        .encode_bytes(&value, "png", &json!({}), &NoMonitor)
        .unwrap()
        .0;
    add_item(&env.lib, &bytes, "png", title).0
}

/// 2 フレームのアニメの GIF を足す。
fn anim_gif(env: &BatchEnv) -> i64 {
    use kura_engine::value::{Frames, Raster};
    let a = Raster::filled(24, 20, PixelFormat::Rgba8, None, &[200, 10, 10, 255]).unwrap();
    let b = Raster::filled(24, 20, PixelFormat::Rgba8, None, &[10, 10, 200, 255]).unwrap();
    let fr = Frames::full(vec![(a, 50), (b, 70)], Default::default(), 0).unwrap();
    let bytes = CodecSet::pinned()
        .encode_bytes(
            &kura_engine::Value::Frames(Arc::new(fr)),
            "gif",
            &json!({}),
            &NoMonitor,
        )
        .unwrap()
        .0;
    add_item(&env.lib, &bytes, "gif", "アニメ").0
}

/// エンジンで直に描いたシートのハッシュ（今の内容を読み、選択の値にして、シートの文書を描いて PNG に書く）。
fn expected_sheet(
    env: &BatchEnv,
    items: &[i64],
    sheet: &kura_engine::selection::SheetParams,
) -> [u8; 32] {
    use kura_engine::render::InputValue;
    use kura_engine::selection;
    let pinned = CodecSet::pinned();
    let limits = env.engine.runtime().unwrap().bulk(|e| e.limits().clone());
    let mut values = Vec::new();
    let mut hashes = Vec::new();
    for id in items {
        let h = head(&env.lib, *id);
        let path = env.lib.layout().content_path(&h.hash, &h.ext);
        let format = crate::import::format_id(&h.ext).unwrap();
        let (v, _) = pinned
            .decode_path(
                &path,
                format,
                &DecodeOptions::default(),
                &limits,
                &NoMonitor,
            )
            .unwrap();
        values.push(v);
        hashes.push(h.hash);
    }
    let frames = selection::frames(&values, sheet, &NoMonitor)
        .unwrap()
        .frames;
    let count = frames.frames().len() as u64;
    let g = selection::sheet_graph(sheet, count).unwrap();
    let engine = kura_engine::Engine::new().unwrap();
    let v = kura_engine::Value::Frames(Arc::new(frames));
    let plan = engine
        .compile(&g, &BTreeMap::from([(InputId(0), v.shape())]))
        .unwrap();
    let out = engine
        .render(
            &plan,
            &BTreeMap::from([(
                InputId(0),
                InputValue {
                    value: v,
                    source: selection::source(&hashes),
                },
            )]),
            &NoMonitor,
        )
        .unwrap();
    let bytes = pinned
        .encode_bytes(&out.outputs[0].value, "png", &json!({}), &NoMonitor)
        .unwrap()
        .0;
    hash_of(&bytes)
}

/// 来歴（作ったアイテムの元を選んだ順に：(元, バージョン, 内容, フレームの数)）。
fn sources_of(lib: &Library, item: i64) -> Vec<(Option<i64>, i64, Vec<u8>, i64)> {
    lib.db()
        .read(|c| {
            let mut stmt = c.prepare(
                "SELECT source_item_id, source_version, source_hash, frames FROM item_sources WHERE item_id = ?1 ORDER BY ord",
            )?;
            let rows = stmt.query_map([item], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .unwrap()
}

/// M1：選んだ順にシートを作る（大きさの違う画像は中央に揃え、アニメは全フレーム、音声・ゴミ箱はスキップする）。できたアイテムは PNG で、
/// 元は描いたファイル（バージョンの行はない）、名前は「{最初の名前} のシート」、来歴は元・バージョン・内容・フレームの数、素材の設定に格子
/// （セル＝最大の大きさ、間隔、コマの数）。内容はエンジンで直に描いたものと同じバイト列。事前チェックの見込みは行と同じで、
/// シートの大きさも同じ。結果の作ったアイテムは 1 つ。
#[test]
fn m1_a_sheet_is_made_from_the_selection_in_order() {
    let env = BatchEnv::new();
    let (a, _) = env.png(1);
    let small = solid_png(&env, 10, 8, [0, 200, 0, 255], "小さい絵");
    let anim = anim_gif(&env);
    let pinned = CodecSet::pinned();
    let (sound, _) = add_audio(
        &env.lib,
        &noise_file(&pinned, "wav", 2, 4_000, 3),
        "wav",
        "音",
    );
    let (gone, _) = env.png(2);
    trash(&env, gone);
    let sheet = kura_engine::selection::SheetParams {
        gap_x: 1,
        gap_y: 2,
        ..Default::default()
    };
    let ids = [a, sound, small, gone, anim];
    let req = merge_req(&ids, sheet);
    let canceled = AtomicBool::new(false);
    let progress = |_: u64, _: u64| {};
    let p = super::batch::precheck_merge(
        &env.lib,
        &env.engine,
        &req,
        &PrecheckCx {
            canceled: &canceled,
            progress: &progress,
        },
    )
    .unwrap();
    let record = run_merge(&env, &req);
    assert_done(&record);
    assert_eq!(outcomes(&env, record.id), predicted(&p), "{p:#?}");
    let result = super::batch::result(env.lib.db(), record.id).unwrap();
    assert!(matches!(result.action, BatchAction::Merge { .. }));
    assert_eq!(result.created.len(), 1);
    let made = result.created[0];
    let codes: Vec<(i64, String, Option<String>)> = env
        .rows(record.id)
        .into_iter()
        .map(|r| (r.0, r.1, r.2))
        .collect();
    assert_eq!(
        codes,
        vec![
            (a, "saved".into(), None),
            (sound, "skipped".into(), Some("Kind".into())),
            (small, "saved".into(), None),
            (gone, "skipped".into(), Some("Trashed".into())),
            (anim, "saved".into(), None),
        ]
    );
    let h = head(&env.lib, made);
    assert_eq!((h.ext.as_str(), h.version), ("png", 0));
    assert_eq!(h.hash, expected_sheet(&env, &[a, small, anim], &sheet));
    assert!(versions_of(&env.lib, made).is_empty(), "元はできたファイル");
    let title: String = env
        .lib
        .db()
        .read(|c| {
            Ok(
                c.query_row("SELECT title FROM items WHERE id = ?1", [made], |r| {
                    r.get(0)
                })?,
            )
        })
        .unwrap();
    assert_eq!(title, "絵1 のシート");
    let src = sources_of(&env.lib, made);
    assert_eq!(
        src.iter().map(|s| (s.0, s.3)).collect::<Vec<_>>(),
        vec![(Some(a), 1), (Some(small), 1), (Some(anim), 2)]
    );
    assert_eq!(src[0].2, head(&env.lib, a).hash.to_vec());
    let grid = env
        .lib
        .db()
        .read(|c| crate::asset::get(c, made))
        .unwrap()
        .settings
        .grid
        .unwrap();
    assert_eq!(
        (grid.cell_w, grid.cell_h, grid.gap_x, grid.gap_y, grid.count),
        (24, 20, 1, 2, Some(4))
    );
    // シートの見込みは、できたシートの大きさと同じ（4 フレーム → 2 列 × 2 行、間隔 1・2）
    let info = p.sheet.unwrap();
    let (w, hh): (i64, i64) = env
        .lib
        .db()
        .read(|c| {
            Ok(c.query_row(
                "SELECT width, height FROM items WHERE id = ?1",
                [made],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .unwrap();
    assert_eq!((info.width as i64, info.height as i64), (w, hh));
    assert_eq!((w, hh), (24 * 2 + 1, 20 * 2 + 2));
    assert_eq!((info.frames, info.columns, info.approximate), (4, 2, false));
    assert_consistent(&env.lib);
}

/// M2：作る途中に強制終了しても（予告のあと・置いたあと・コミットのあと）、開き直すと残りから作り、シートはちょうど 1 枚で、
/// どの行も同じアイテムを指す。
#[test]
fn m2_a_crash_while_merging_makes_exactly_one_sheet() {
    for at in [Fault::AfterAnnounce, Fault::AfterPlace, Fault::AfterCommit] {
        let env = BatchEnv::with(None, Some((0, at)), true);
        let ids: Vec<i64> = (1..=3).map(|k| env.png(k).0).collect();
        let record = run_merge(&env, &merge_req(&ids, Default::default()));
        assert_eq!(record.state, JobState::Failed, "{at:?}");
        let job = record.id;
        let (dir, session) = reopen(env, job);
        let lib = session.library();
        assert_done(&session.jobs().get(job).unwrap());
        let rows = rows_of(lib, job);
        let made = rows[0].4.unwrap();
        for row in &rows {
            assert_eq!((row.1.as_str(), row.4), ("saved", Some(made)), "{at:?}");
        }
        let sheets: i64 = lib
            .db()
            .read(|c| {
                Ok(c.query_row(
                    "SELECT count(DISTINCT item_id) FROM item_sources",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(sheets, 1, "{at:?}");
        // 結果は行から読む（コミットのあとに落ちて開き直しても「作りました」）
        let record = session.jobs().get(job).unwrap();
        assert_eq!(result_of(&record)["made"], made, "{at:?}");
        assert!(
            record
                .message
                .as_deref()
                .unwrap_or("")
                .contains("作りました"),
            "{at:?} {:?}",
            record.message
        );
        assert_consistent(lib);
        drop(session);
        drop(dir);
    }
}

/// M3：シートの一括処理を元に戻すと、作ったシートをゴミ箱へ入れる（元は変えない）。作ったあとに保存したシートは Changed。
#[test]
fn m3_undoing_a_sheet_trashes_it() {
    let env = BatchEnv::new();
    let ids: Vec<i64> = (1..=2).map(|k| env.png(k).0).collect();
    let record = run_merge(&env, &merge_req(&ids, Default::default()));
    let made = super::batch::result(env.lib.db(), record.id)
        .unwrap()
        .created[0];
    assert_eq!(
        super::batch::result(env.lib.db(), record.id)
            .unwrap()
            .undo
            .available,
        1
    );
    let undo = undo_and_wait(&env, record.id);
    assert_done(&undo);
    let rows = env.rows(undo.id);
    assert_eq!(
        (rows.len(), rows[0].0, rows[0].1.as_str()),
        (1, made, "saved")
    );
    assert!(head(&env.lib, made).trashed);
    for id in &ids {
        assert!(!head(&env.lib, *id).trashed);
    }
    // 作ったあとに保存したシートは戻さない
    let ids2: Vec<i64> = (3..=4).map(|k| env.png(k).0).collect();
    let record = run_merge(&env, &merge_req(&ids2, Default::default()));
    let made2 = super::batch::result(env.lib.db(), record.id)
        .unwrap()
        .created[0];
    overwrite(&env, made2, doc(&[flip("vertical")], None));
    let undo = undo_and_wait(&env, record.id);
    assert_eq!(
        (
            env.rows(undo.id)[0].1.as_str(),
            env.rows(undo.id)[0].2.as_deref()
        ),
        ("skipped", Some("Changed"))
    );
    assert!(!head(&env.lib, made2).trashed);
    assert_consistent(&env.lib);
}

/// M4：同じ選択でもう一度作ると、同じ内容のアイテムがあるので作らずに existing（行は前のシートを指す）。待ちのまま一時停止すると
/// 行は pending のまま、再開すると作る。待ちのまま中止すると canceled で作らない。名前が空・どれもないなら Invalid。
#[test]
fn m4_existing_pause_cancel_and_refusals() {
    let env = BatchEnv::with(None, None, false);
    let ids: Vec<i64> = (1..=2).map(|k| env.png(k).0).collect();
    let req = merge_req(&ids, Default::default());
    let job = super::batch::start_merge(&env.jobs, &req).unwrap();
    env.jobs.pause(job).unwrap();
    env.jobs.start().unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_eq!(env.jobs.get(job).unwrap().state, JobState::Paused);
    assert!(env.rows(job).iter().all(|r| r.1 == "pending"));
    env.jobs.resume(job).unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_done(&env.jobs.get(job).unwrap());
    let made = env.rows(job)[0].4.unwrap();
    let again = run_merge(&env, &req);
    assert_done(&again);
    assert_eq!(result_of(&again)["existing"], made);
    assert!(result_of(&again)["made"].is_null());
    assert!(
        again
            .message
            .as_deref()
            .unwrap_or("")
            .contains("新しく作りませんでした"),
        "{:?}",
        again.message
    );
    for row in env.rows(again.id) {
        assert_eq!(
            (row.1.as_str(), row.2.as_deref(), row.4),
            ("existing", Some("Existing"), Some(made))
        );
    }
    let canceled = super::batch::start_merge(&env.jobs, &req).unwrap();
    env.jobs.pause(canceled).unwrap();
    env.jobs.cancel(canceled).unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_eq!(env.jobs.get(canceled).unwrap().state, JobState::Canceled);
    assert!(env.rows(canceled).iter().all(|r| r.1 == "canceled"));
    let mut empty = req.clone();
    empty.name = "  ".into();
    assert!(matches!(
        super::batch::start_merge(&env.jobs, &empty),
        Err(crate::CoreError::Invalid(_))
    ));
    assert!(matches!(
        super::batch::start_merge(&env.jobs, &merge_req(&[9_999_999], Default::default())),
        Err(crate::CoreError::Invalid(_))
    ));
    let items: i64 = count(
        &env.lib,
        "SELECT count(*) FROM items WHERE id IN (SELECT item_id FROM item_sources)",
    );
    assert_eq!(items, 1);
    assert_consistent(&env.lib);
}

/// RGB の PNG を足す（アルファなし。ICC があれば付ける）。
fn rgb_png(env: &BatchEnv, rgb: [u8; 3], icc: Option<Vec<u8>>, title: &str) -> i64 {
    let px = kura_engine::value::Raster::filled(6, 4, PixelFormat::Rgb8, None, &rgb).unwrap();
    let value = kura_engine::Value::Image(Arc::new(kura_engine::value::Image {
        px,
        meta: kura_engine::value::ImageMeta {
            icc: icc.map(Arc::new),
            ..Default::default()
        },
    }));
    let bytes = CodecSet::pinned()
        .encode_bytes(&value, "png", &json!({}), &NoMonitor)
        .unwrap()
        .0;
    add_item(&env.lib, &bytes, "png", title).0
}

/// シートを読み直した値。
fn sheet_value(env: &BatchEnv, item: i64) -> kura_engine::Value {
    let h = head(&env.lib, item);
    let limits = env.engine.runtime().unwrap().bulk(|e| e.limits().clone());
    CodecSet::pinned()
        .decode_path(
            &env.lib.layout().content_path(&h.hash, &h.ext),
            "png",
            &DecodeOptions::default(),
            &limits,
            &NoMonitor,
        )
        .unwrap()
        .0
}

/// M5：アルファのない画像（RGB）だけでも、透明の fill を指定すればシートを作れる（形式を広げる）。すべての元の ICC が同じなら
/// シートに運び、違えば持たずに警告を結果に残す。
#[test]
fn m5_fill_widens_and_the_icc_is_carried_when_shared() {
    let env = BatchEnv::new();
    let icc = vec![9u8; 200];
    let a = rgb_png(&env, [10, 20, 30], Some(icc.clone()), "赤");
    let b = rgb_png(&env, [40, 50, 60], Some(icc.clone()), "青");
    let sheet = kura_engine::selection::SheetParams {
        fill: Some([0, 0, 0, 0]),
        gap_x: 2,
        ..Default::default()
    };
    let record = run_merge(&env, &merge_req(&[a, b], sheet));
    assert_done(&record);
    let made = result_of(&record)["made"].as_i64().unwrap();
    let kura_engine::Value::Image(img) = sheet_value(&env, made) else {
        panic!()
    };
    assert_eq!(img.px.format(), PixelFormat::Rgba8);
    assert_eq!(img.px.pixel(6, 0), Some(&[0, 0, 0, 0][..]), "間隔は透明");
    assert_eq!(img.meta.icc.as_deref(), Some(&icc));
    assert!(
        super::batch::result(env.lib.db(), record.id)
            .unwrap()
            .warnings
            .is_empty()
    );
    // ICC が違えば持たず、警告を残す
    let c = rgb_png(&env, [70, 80, 90], None, "緑");
    let record = run_merge(&env, &merge_req(&[a, c], Default::default()));
    assert_done(&record);
    let made = result_of(&record)["made"].as_i64().unwrap();
    let kura_engine::Value::Image(img) = sheet_value(&env, made) else {
        panic!()
    };
    assert_eq!(img.meta.icc, None);
    let warnings = super::batch::result(env.lib.db(), record.id)
        .unwrap()
        .warnings;
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("sRGB"), "{warnings:?}");
    assert_consistent(&env.lib);
}

/// M6：N → 1 が待っている間も、並べる元は開ける・保存できる（元を読むだけ。読むのは処理するときの今で、来歴に残る）。
#[test]
fn m6_a_pending_merge_does_not_block_its_sources() {
    let env = BatchEnv::with(None, None, false);
    let ids: Vec<i64> = (1..=2).map(|k| env.png(k).0).collect();
    let job = super::batch::start_merge(&env.jobs, &merge_req(&ids, Default::default())).unwrap();
    for id in &ids {
        let id = *id;
        assert_eq!(
            env.lib
                .db()
                .read(move |c| super::save::pending_save(c, id))
                .unwrap(),
            None
        );
    }
    env.jobs.start().unwrap();
    overwrite(&env, ids[0], doc(&[flip("vertical")], None));
    assert!(env.jobs.wait_idle(WAIT));
    assert_done(&env.jobs.get(job).unwrap());
    let made = env.rows(job)[0].4.unwrap();
    // 来歴は読んだときのヘッド（保存のあとならバージョン 1、前ならバージョン 0）
    let src = sources_of(&env.lib, made);
    assert_eq!(src.len(), 2);
    assert!(matches!(src[0].1, 0 | 1), "{src:?}");
    assert_eq!(src[1].1, 0);
    assert_consistent(&env.lib);
}

/// M7：N → 1 は保存のジョブに譲る（読む途中に保存が投入されたら止めて待ちに戻り、保存のあとに読み直して 1 枚だけ作る）。
#[test]
fn m7_a_merge_yields_to_a_save() {
    let saw_queued = Arc::new(AtomicBool::new(false));
    let slot: Arc<Mutex<Option<Weak<JobManager>>>> = Arc::default();
    let fired = Arc::new(AtomicBool::new(false));
    let env = {
        let (slot, fired) = (slot.clone(), fired.clone());
        BatchEnv::build(
            None,
            None,
            true,
            Hooks {
                prepare: Some(Arc::new(move |_lib: &Library, _item| {
                    if !fired.swap(true, Ordering::SeqCst)
                        && let Some(jobs) = slot.lock().unwrap().as_ref().and_then(Weak::upgrade)
                    {
                        jobs.enqueue(JobKind::Edit, "{}".into()).unwrap();
                        // 監視が譲る指示を読むまで待つ（読む途中で止まるように）
                        std::thread::sleep(Duration::from_millis(200));
                    }
                })),
                edit: Some(Arc::new(WaitsForTheBatch {
                    saw_queued: saw_queued.clone(),
                })),
                ..Hooks::default()
            },
        )
    };
    *slot.lock().unwrap() = Some(Arc::downgrade(&env.jobs));
    let ids: Vec<i64> = (1..=4).map(|k| env.png(k).0).collect();
    let record = run_merge(&env, &merge_req(&ids, Default::default()));
    assert_done(&record);
    assert!(saw_queued.load(Ordering::SeqCst), "N → 1 が譲らなかった");
    let log = std::fs::read_to_string(env.lib.layout().job_log_path(record.id)).unwrap();
    assert!(log.contains("ほかのジョブに譲るため中断"), "{log}");
    let sheets = count(&env.lib, "SELECT count(DISTINCT item_id) FROM item_sources");
    assert_eq!(sheets, 1);
    assert!(env.rows(record.id).iter().all(|r| r.1 == "saved"));
    assert_consistent(&env.lib);
}

/// M8：シートの引数（間隔・1 行の数）は投入前と事前チェックで確認する（Invalid）。画像でも音声でもない元は N → 1 の言葉でスキップする。
/// 事前チェックの 1 行の数は実際に並ぶ数。
#[test]
fn m8_sheet_params_are_checked_before_queueing() {
    let env = BatchEnv::new();
    let (a, _) = env.png(1);
    let (video, _) = add_item(&env.lib, b"fake movie bytes", "mp4", "動画");
    env.lib
        .db()
        .write(move |tx| {
            tx.execute(
                "UPDATE items SET kind = 'video', proxy_state = 'pending', analysis_state = 'not_needed' WHERE id = ?1",
                [video],
            )?;
            Ok(())
        })
        .unwrap();
    let bad = kura_engine::selection::SheetParams {
        gap_x: kura_engine::selection::MAX_GAP + 1,
        ..Default::default()
    };
    assert!(matches!(
        super::batch::start_merge(&env.jobs, &merge_req(&[a], bad)),
        Err(crate::CoreError::Invalid(_))
    ));
    let canceled = AtomicBool::new(false);
    let progress = |_: u64, _: u64| {};
    let cx = PrecheckCx {
        canceled: &canceled,
        progress: &progress,
    };
    assert!(matches!(
        super::batch::precheck_merge(&env.lib, &env.engine, &merge_req(&[a], bad), &cx),
        Err(crate::CoreError::Invalid(_))
    ));
    let p = super::batch::precheck_merge(
        &env.lib,
        &env.engine,
        &merge_req(&[a, video], Default::default()),
        &cx,
    )
    .unwrap();
    assert_eq!(p.skips.len(), 1);
    assert!(
        p.skips[0].message.contains("スプライトシートにできません"),
        "{:?}",
        p.skips[0]
    );
    let p = super::batch::precheck_merge(
        &env.lib,
        &env.engine,
        &merge_req(
            &[a],
            kura_engine::selection::SheetParams {
                columns: Some(8),
                ..Default::default()
            },
        ),
        &cx,
    )
    .unwrap();
    assert_eq!(p.sheet.unwrap().columns, 1);
    assert_consistent(&env.lib);
}

// ---- M19 段 8：画像の調整・効果・任意角回転・自動補正の一括通し（B18）と事前チェック（C6）----

/// 合成の Display P3 ICC プロファイル（`imaging::icc::is_display_p3` が true になる最小構成）。
fn display_p3_icc() -> Vec<u8> {
    let pack_s15 = |v: f64| ((v * 65_536.0).round() as i32).to_be_bytes();
    let xyz = |v: [f64; 3]| -> Vec<u8> {
        let mut t = b"XYZ \0\0\0\0".to_vec();
        for c in v {
            t.extend_from_slice(&pack_s15(c));
        }
        t
    };
    let mut trc = b"para\0\0\0\0".to_vec();
    trc.extend_from_slice(&3u16.to_be_bytes());
    trc.extend_from_slice(&0u16.to_be_bytes());
    for p in [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.040_45] {
        trc.extend_from_slice(&pack_s15(p));
    }
    let tags: &[(&[u8; 4], Vec<u8>)] = &[
        (b"wtpt", xyz([0.964_2, 1.0, 0.824_9])),
        (b"rXYZ", xyz([0.515_121, 0.241_196, -0.001_053])),
        (b"gXYZ", xyz([0.291_977, 0.692_245, 0.041_885])),
        (b"bXYZ", xyz([0.157_104, 0.066_574, 0.784_073])),
        (b"rTRC", trc.clone()),
        (b"gTRC", trc.clone()),
        (b"bTRC", trc),
    ];
    let mut header = vec![0u8; 128];
    header[16..20].copy_from_slice(b"RGB ");
    header[20..24].copy_from_slice(b"XYZ ");
    header[36..40].copy_from_slice(b"acsp");
    let mut table = (tags.len() as u32).to_be_bytes().to_vec();
    let mut body = Vec::new();
    let base = 132 + tags.len() * 12;
    for (sig, data) in tags {
        table.extend_from_slice(*sig);
        table.extend_from_slice(&((base + body.len()) as u32).to_be_bytes());
        table.extend_from_slice(&(data.len() as u32).to_be_bytes());
        body.extend_from_slice(data);
        while !body.len().is_multiple_of(4) {
            body.push(0);
        }
    }
    let mut out = [header, table, body].concat();
    let len = out.len() as u32;
    out[0..4].copy_from_slice(&len.to_be_bytes());
    out
}

/// グラデーション＋色かぶりを持つ PNG を作る（アイテムごとに明暗・色味を変えられる）。
fn gradient_png(w: u32, h: u32, fmt: PixelFormat, bias: [i16; 3], icc: Option<Vec<u8>>) -> Vec<u8> {
    use kura_engine::value::{Image, ImageMeta, Palette, Raster};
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

/// M19 レシピ A：調整 9 + 任意角回転 1 + 効果 4（シード付き noise 込み）+ 自動補正 2 = 16 操作。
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

/// M19 レシピ B：残りの調整 3 操作（ポスタライズ・2 値化・階調反転）。A と合わせて M19 全 19 操作。
fn m19_recipe_b() -> Graph {
    let mut g = Graph::new_single();
    g.push_linear("adjust.posterize", 1, json!({ "levels": 10 }), 0)
        .unwrap();
    g.push_linear("adjust.threshold", 1, json!({ "level": 128 }), 0)
        .unwrap();
    g.push_linear("adjust.invert", 1, json!({}), 0).unwrap();
    g
}

/// 別の新しい環境で 1 件をエディタ経路（open → Edit::Replace → save）で保存したヘッドのハッシュを返す（E4 検証用）。
fn editor_save_hash(bytes: &[u8], graph: &Graph) -> [u8; 32] {
    use super::editor::{self, EditorEnv, OpenRequest, SaveMode, Step, Viewport};
    use kura_engine::session::{CommitMode, Edit};
    let env = BatchEnv::new();
    let (item, _) = add_item(&env.lib, bytes, "png", "比較");
    let ed = EditorEnv {
        library: &env.lib,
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

/// B18（M19 段 8。docs/editing.md §19.8・roadmap M19 完了条件）：
/// M19 の全 19 操作（調整 12・効果 4［シード付き noise 込み］・任意角回転 1・自動補正 2）を含むレシピを
/// `Rgb8`（暗暖・明寒）・`Rgba8`・`Gray8`・`Indexed8`・Display P3 ICC 付き・`Rgb16` の 7 アイテムに一括適用し、次を確認する：
/// 1. 上書き・別名・編集済みアイテムのヘッドへの連結・一括 Undo がすべて正しく動く。
/// 2. E4：全アイテムでエディタ保存（`editor::open` → `Edit::Replace` → `editor::save`）と一括保存の出力ファイル BLAKE3 ハッシュが
///    バイト単位で完全一致する。Display P3 ICC も保持される。
/// 3. 自動補正（`auto_levels`・`auto_white_balance`）はアイテムごとに独立に解析される。
/// 4. シード付き `filter.noise` を含むレシピはスレッド数（1 vs 4）に依らずバイト一致する（E4・NFR-16）。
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

    // 1. レシピ A（16 操作）を上書き一括適用＋E4 バイト一致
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
        let ed_hash = editor_save_hash(bytes, &graph_a);
        assert_eq!(
            batch_hash, ed_hash,
            "{name}: E4 違反（一括とエディタ保存のバイト列が違います）"
        );
    }
    // Display P3 ICC が保存後のファイルにも保持される
    let Value::Image(p3_out) = sheet_value(&env, items[5].0) else {
        panic!("画像ではありません")
    };
    assert_eq!(p3_out.meta.icc.as_deref(), Some(&p3));

    // 2. 一括 Undo：全 7 アイテムが元のハッシュへ戻る
    let undo_a = undo_and_wait(&env, rec_a.id);
    assert_done(&undo_a);
    for (id, orig_hash, name, _) in &items {
        assert_eq!(
            head(&env.lib, *id).hash,
            *orig_hash,
            "{name}: Undo 後に元に戻っていません"
        );
    }

    // 3. レシピ B（残り 3 操作）の別名一括適用＋E4 バイト一致（元は変わらない）
    let graph_b = m19_recipe_b();
    let recipe_b = env.recipe("M19 グラフィック", &graph_b, Vec::new());
    let save_as = BatchMode::SaveAs {
        name: super::batch::DEFAULT_SAVE_AS_NAME.into(),
    };
    let rec_b = env.run(recipe_b, &[items[2].0, items[3].0], save_as);
    assert_done(&rec_b);
    for (row, &(_, orig_hash, name, bytes)) in env.rows(rec_b.id).iter().zip(&[items[2], items[3]])
    {
        assert_eq!(row.1, "saved", "{name}: {row:?}");
        assert_eq!(
            head(&env.lib, row.0).hash,
            orig_hash,
            "{name}: 別名で元が変わっています"
        );
        let out_id = row.4.unwrap();
        assert_eq!(
            head(&env.lib, out_id).hash,
            editor_save_hash(bytes, &graph_b),
            "{name}: 別名保存が E4 違反"
        );
    }

    // 4. 編集済みアイテムのヘッドへの連結（exposure 適用済み → レシピ B を上書き）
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
    let rec_comp = env.run(recipe_b, &[items[0].0], BatchMode::Overwrite);
    assert_done(&rec_comp);
    let combined = kura_engine::doc::compose(&pre_edit, &graph_b).unwrap();
    assert_eq!(
        head(&env.lib, items[0].0).hash,
        editor_save_hash(items[0].3, &combined),
        "編集済みアイテムのヘッドへの連結が E4 違反"
    );

    // 5. 自動補正のアイテム別解析検証（明暗・色かぶりの異なる 2 枚でそれぞれ固有の解析結果が該当する）
    use kura_engine::analysis::AnalysisOutput as _;
    use kura_engine::analysis::image::histogram::HistogramOutput;
    use kura_engine::ops::adjust::auto_levels::auto_levels_params;
    use kura_engine::ops::adjust::auto_white_balance::auto_white_balance_params;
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
    assert_ne!(
        warm_lvl, cool_lvl,
        "auto_levels が異なる画像で同じ解析結果になりました"
    );
    let warm_wb = auto_white_balance_params(&warm_h, 100.0);
    let cool_wb = auto_white_balance_params(&cool_h, 100.0);
    assert_ne!(
        warm_wb, cool_wb,
        "auto_white_balance が異なる画像で同じ解析結果になりました"
    );
    // 同じ自動補正レシピを 2 枚へ一括適用すると、それぞれの解析結果が独立に効く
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
    // 暖側の静的解を寒側に適用した結果とは異なる（寒側固有の解析が効いている証拠）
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
        editor_save_hash(items[1].3, &cool_auto_lvl),
        "auto_levels がアイテムごとに独立に効いていません"
    );

    // 6. シード付き filter.noise を含むレシピ A のスレッド数非依存決定性（1 スレッド vs 4 スレッド）
    let env_1t = BatchEnv::with_runtime(None, Some(1));
    let env_4t = BatchEnv::with_runtime(None, Some(4));
    let (id_1t, _) = add_item(&env_1t.lib, items[0].3, "png", "1t");
    let (id_4t, _) = add_item(&env_4t.lib, items[0].3, "png", "4t");
    let r_1t = env_1t.recipe("A", &graph_a, Vec::new());
    let r_4t = env_4t.recipe("A", &graph_a, Vec::new());
    assert_done(&env_1t.run(r_1t, &[id_1t], BatchMode::Overwrite));
    assert_done(&env_4t.run(r_4t, &[id_4t], BatchMode::Overwrite));
    assert_eq!(
        head(&env_1t.lib, id_1t).hash,
        head(&env_4t.lib, id_4t).hash,
        "シード付き filter.noise の結果がスレッド数（1 vs 4）で異なりました"
    );
    assert_consistent(&env.lib);
    assert_consistent(&env_1t.lib);
    assert_consistent(&env_4t.lib);
}

/// C6（M19 段 8。docs/editing.md §19.8・ADR-195）：
/// 1. `filter.gaussian_blur(σ=250)`・`filter.unsharp_mask(r=250)`・`image.rotate(15°, expand, lanczos3)` の
///    `precheck.memory_peak` に各 `Op::work_bytes` が確実に加算される。
/// 2. 狭いメモリ予算で軽量 `adjust.exposure` は成功見込み、大作業領域操作は `TooLarge` 失敗見込みと予測され、
///    実際の一括実行結果（`outcomes == predicted`）と完全一致する。
/// 3. `Gray8 → Rgb8` の形式拡張が `disk.new_bytes` の 3 倍見積もりに反映され、`Rgb8` への `rotate(keep)`＋JPEG 保存で
///    `Loss::Alpha` が事前警告される（`rotate(crop)`＋JPEG では `Loss::Alpha` が出ず保存できる）。
/// 4. `auto_levels`・`auto_white_balance` が音声・アニメーション（`Frames`）に対して `NotApplicable` スキップと予測し、
///    実結果と一致する。
#[test]
fn c6_m19_precheck_work_bytes_format_widening_and_skips() {
    // 1. work_bytes の加算確認（320×240 Rgb8）
    let big_png = gradient_png(320, 240, PixelFormat::Rgb8, [0, 0, 0], None);
    let probe = BatchEnv::with_runtime(None, Some(2));
    let (img_id, _) = add_item(&probe.lib, &big_png, "png", "大画像");

    let g_exp = doc(&[("adjust.exposure", json!({ "ev": 0.5 }))], None);
    let g_blur = doc(
        &[("filter.gaussian_blur", json!({ "radius": 250.0 }))],
        None,
    );
    let g_usm = doc(
        &[(
            "filter.unsharp_mask",
            json!({ "amount": 150.0, "radius": 250.0, "threshold": 0 }),
        )],
        None,
    );
    let g_rot_exp = doc(
        &[(
            "image.rotate",
            json!({ "angle": 15.0, "canvas": "expand", "filter": "lanczos3" }),
        )],
        None,
    );
    let g_rot_exp_nearest = doc(
        &[(
            "image.rotate",
            json!({ "angle": 15.0, "canvas": "expand", "filter": "nearest" }),
        )],
        None,
    );
    let g_rot_crop = doc(
        &[(
            "image.rotate",
            json!({ "angle": 15.0, "canvas": "crop", "filter": "lanczos3" }),
        )],
        None,
    );

    let r_exp = probe.recipe("露光", &g_exp, Vec::new());
    let r_blur = probe.recipe("ぼかし250", &g_blur, Vec::new());
    let r_usm = probe.recipe("シャープ250", &g_usm, Vec::new());
    let r_rot = probe.recipe("回転expand", &g_rot_exp, Vec::new());
    let r_rot_nearest = probe.recipe("回転expand_nearest", &g_rot_exp_nearest, Vec::new());
    let r_rot_crop = probe.recipe("回転crop", &g_rot_crop, Vec::new());

    let p_exp = precheck_of(
        &probe,
        RecipeSource::Recipe(r_exp),
        &[img_id],
        BatchMode::Overwrite,
        false,
    );
    let p_blur = precheck_of(
        &probe,
        RecipeSource::Recipe(r_blur),
        &[img_id],
        BatchMode::Overwrite,
        false,
    );
    let p_usm = precheck_of(
        &probe,
        RecipeSource::Recipe(r_usm),
        &[img_id],
        BatchMode::Overwrite,
        false,
    );
    let p_rot = precheck_of(
        &probe,
        RecipeSource::Recipe(r_rot),
        &[img_id],
        BatchMode::Overwrite,
        false,
    );
    let p_rot_nearest = precheck_of(
        &probe,
        RecipeSource::Recipe(r_rot_nearest),
        &[img_id],
        BatchMode::Overwrite,
        false,
    );
    let p_rot_crop = precheck_of(
        &probe,
        RecipeSource::Recipe(r_rot_crop),
        &[img_id],
        BatchMode::Overwrite,
        false,
    );

    assert!(
        p_blur.memory_peak > p_exp.memory_peak,
        "gaussian_blur(250) の work_bytes が見積もりに載っていません: blur={} vs exp={}",
        p_blur.memory_peak,
        p_exp.memory_peak
    );
    assert!(
        p_usm.memory_peak > p_exp.memory_peak,
        "unsharp_mask(250) の work_bytes が見積もりに載っていません: usm={} vs exp={}",
        p_usm.memory_peak,
        p_exp.memory_peak
    );
    assert!(
        p_rot.memory_peak > p_rot_nearest.memory_peak,
        "rotate(expand, lanczos3) の work_bytes が同一出力サイズの nearest より大きくありません: lanczos3={} vs nearest={}",
        p_rot.memory_peak,
        p_rot_nearest.memory_peak
    );
    assert!(
        p_rot_crop.memory_peak > p_exp.memory_peak,
        "出力が縮小する rotate(crop, lanczos3) でも Rotate::work_bytes が見積もりに載っていません: rot_crop={} vs exp={}",
        p_rot_crop.memory_peak,
        p_exp.memory_peak
    );

    // 2. 狭い予算で exposure は成功見込み、大作業領域 3 操作は TooLarge 予測＆実結果一致
    let min_heavy = p_blur
        .memory_peak
        .min(p_usm.memory_peak)
        .min(p_rot.memory_peak);
    assert!(
        min_heavy > p_exp.memory_peak + 1024,
        "重い操作 ({min_heavy}) と軽量操作 ({}) の差が小さすぎます",
        p_exp.memory_peak
    );
    let tight_budget = p_exp.memory_peak + (min_heavy - p_exp.memory_peak) / 2;
    let tight = BatchEnv::with_runtime(Some(tight_budget), Some(2));
    let (tight_img, _) = add_item(&tight.lib, &big_png, "png", "予算確認");
    let tr_exp = tight.recipe("露光", &g_exp, Vec::new());
    let tr_blur = tight.recipe("ぼかし250", &g_blur, Vec::new());
    let tr_usm = tight.recipe("シャープ250", &g_usm, Vec::new());
    let tr_rot = tight.recipe("回転expand", &g_rot_exp, Vec::new());

    for (name, rec, expect_too_large) in [
        ("exposure", tr_exp, false),
        ("blur250", tr_blur, true),
        ("usm250", tr_usm, true),
        ("rotate_expand", tr_rot, true),
    ] {
        let p = precheck_of(
            &tight,
            RecipeSource::Recipe(rec),
            &[tight_img],
            BatchMode::Overwrite,
            false,
        );
        if expect_too_large {
            assert!(
                p.apply.is_empty(),
                "{name}: 予算超過なのに apply 扱い {p:#?}"
            );
            assert_eq!(
                p.skips.len(),
                1,
                "{name}: TooLarge スキップが 1 件ではありません {p:#?}"
            );
            assert_eq!(
                (p.skips[0].state.as_str(), p.skips[0].code.as_str()),
                ("failed", "TooLarge"),
                "{name}: {p:#?}"
            );
        } else {
            assert_eq!(p.apply, vec![tight_img], "{name}: {p:#?}");
            assert!(p.skips.is_empty(), "{name}: {p:#?}");
        }
        let job = tight.run(rec, &[tight_img], BatchMode::Overwrite);
        assert_done(&job);
        assert_eq!(
            outcomes(&tight, job.id),
            predicted(&p),
            "{name}: 事前チェックの見込みと実結果が一致しません"
        );
    }

    // 3. Gray8 → Rgb8 形式拡張のディスク見積もり 3 倍反映と、Rgb8 + rotate(keep/crop) + JPEG の Loss::Alpha
    let env = BatchEnv::new();
    let gray_bytes = gradient_png(64, 64, PixelFormat::Gray8, [0, 0, 0], None);
    let rgb_bytes = gradient_png(64, 64, PixelFormat::Rgb8, [0, 0, 0], None);
    let (gray_id, _) = add_item(&env.lib, &gray_bytes, "png", "グレー");
    let (rgb_id, _) = add_item(&env.lib, &rgb_bytes, "png", "RGB");

    let r_gray_keep = env.recipe("露光", &g_exp, Vec::new());
    let r_gray_widen = env.recipe(
        "HSL 着色",
        &doc(
            &[(
                "adjust.hsl",
                json!({ "mode": "colorize", "colorHue": 210.0, "colorSaturation": 45.0 }),
            )],
            None,
        ),
        Vec::new(),
    );
    let p_keep = precheck_of(
        &env,
        RecipeSource::Recipe(r_gray_keep),
        &[gray_id],
        BatchMode::Overwrite,
        false,
    );
    let p_widen = precheck_of(
        &env,
        RecipeSource::Recipe(r_gray_widen),
        &[gray_id],
        BatchMode::Overwrite,
        false,
    );
    assert_eq!(
        p_widen.disk.new_bytes,
        p_keep.disk.new_bytes * 3,
        "Gray8 → Rgb8 の 3 倍ディスク見積もりが反映されていません: widen={} vs keep={}",
        p_widen.disk.new_bytes,
        p_keep.disk.new_bytes
    );

    let r_rot_keep_jpg = env.recipe(
        "回転keep JPEG",
        &doc(
            &[(
                "image.rotate",
                json!({ "angle": 15.0, "canvas": "keep", "filter": "lanczos3" }),
            )],
            Some("jpeg"),
        ),
        Vec::new(),
    );
    let p_keep_jpg = precheck_of(
        &env,
        RecipeSource::Recipe(r_rot_keep_jpg),
        &[rgb_id],
        BatchMode::Overwrite,
        false,
    );
    assert!(
        p_keep_jpg
            .losses
            .iter()
            .any(|l| l.loss == Loss::Alpha && l.items == vec![rgb_id]),
        "rotate(keep)+JPEG で Rgb8→Rgba8 による Loss::Alpha が出ていません: {p_keep_jpg:#?}"
    );
    let job_keep_jpg = env.run(r_rot_keep_jpg, &[rgb_id], BatchMode::Overwrite);
    assert_eq!(
        outcomes(&env, job_keep_jpg.id)[&rgb_id],
        ("failed".into(), Some("Unsupported".into()))
    );

    let r_rot_crop_jpg = env.recipe(
        "回転crop JPEG",
        &doc(
            &[(
                "image.rotate",
                json!({ "angle": 15.0, "canvas": "crop", "filter": "lanczos3" }),
            )],
            Some("jpeg"),
        ),
        Vec::new(),
    );
    let p_crop_jpg = precheck_of(
        &env,
        RecipeSource::Recipe(r_rot_crop_jpg),
        &[rgb_id],
        BatchMode::Overwrite,
        false,
    );
    assert!(
        p_crop_jpg.losses.iter().all(|l| l.loss != Loss::Alpha),
        "rotate(crop)+JPEG に不要な Loss::Alpha が出ています: {p_crop_jpg:#?}"
    );
    let job_crop_jpg = env.run(r_rot_crop_jpg, &[rgb_id], BatchMode::Overwrite);
    assert_eq!(env.rows(job_crop_jpg.id)[0].1, "saved");

    // 4. auto_levels / auto_white_balance の Audio・Frames に対する NotApplicable スキップ予測と一致
    let (still, _) = env.png(41);
    let anim = anim_gif(&env);
    let wav = noise_file(&CodecSet::pinned(), "wav", 2, 4_000, 42);
    let (sound, _) = add_audio(&env.lib, &wav, "wav", "音声");
    let mix = [still, anim, sound];

    for (name, g) in [
        (
            "auto_levels",
            doc(
                &[(
                    "adjust.auto_levels",
                    json!({ "clip": 0.5, "perChannel": false }),
                )],
                None,
            ),
        ),
        (
            "auto_white_balance",
            doc(
                &[("adjust.auto_white_balance", json!({ "amount": 80 }))],
                None,
            ),
        ),
    ] {
        let rec = env.recipe(name, &g, Vec::new());
        let p = precheck_of(
            &env,
            RecipeSource::Recipe(rec),
            &mix,
            BatchMode::Overwrite,
            false,
        );
        assert_eq!(p.apply, vec![still], "{name}: {p:#?}");
        let skipped: BTreeMap<i64, (String, Option<String>)> = predicted(&p);
        assert_eq!(
            skipped[&anim],
            ("skipped".into(), Some("NotApplicable".into())),
            "{name}: Frames が NotApplicable になりません"
        );
        assert_eq!(
            skipped[&sound],
            ("skipped".into(), Some("NotApplicable".into())),
            "{name}: Audio が NotApplicable になりません"
        );
        let job = env.run(rec, &mix, BatchMode::Overwrite);
        assert_done(&job);
        assert_eq!(
            outcomes(&env, job.id),
            skipped,
            "{name}: 事前チェックと実結果が一致しません"
        );
    }

    assert_consistent(&probe.lib);
    assert_consistent(&tight.lib);
    assert_consistent(&env.lib);
}

// ---- M21 段 3：マスク付き DAG レシピの一括通し（B19）と事前チェック（C7）----

/// 別の新しい環境で 1 件を任意の拡張子でエディタ経路保存したヘッドのハッシュを返す（E4 検証用）。
fn editor_save_hash_ext(bytes: &[u8], ext: &str, graph: &Graph) -> [u8; 32] {
    use super::editor::{self, EditorEnv, OpenRequest, SaveMode, Step, Viewport};
    use kura_engine::session::{CommitMode, Edit};
    let env = BatchEnv::new();
    let (item, _) = add_item(&env.lib, bytes, ext, "比較");
    let ed = EditorEnv {
        library: &env.lib,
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

/// グラデーション PNG を JPEG でエンコードしたバイト列を作る（不透明 Rgb8）。
fn gradient_jpeg(w: u32, h: u32, bias: [i16; 3]) -> Vec<u8> {
    let png = gradient_png(w, h, PixelFormat::Rgb8, bias, None);
    let val = decode_pinned(&png, "png");
    CodecSet::pinned()
        .encode_bytes(&val, "jpeg", &json!({ "quality": 90 }), &NoMonitor)
        .unwrap()
        .0
}

/// マスク付き調整ダイヤモンド文書（`layer.blend(in0, adjust(in0), mask.refine(mask.color_range(in0)))`）。
fn m21_masked_adjust_graph(op: &str, op_params: serde_json::Value) -> Graph {
    use kura_engine::doc::{Node, NodeId, PortRef};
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

/// `mask.fill` DAG 文書（`mask.fill(in0, mask.refine(mask.color_range(in0)))`）。
fn m21_mask_fill_graph(color: [u8; 4], opacity: f64, blend: &str, out_fmt: Option<&str>) -> Graph {
    use kura_engine::doc::{Node, NodeId, PortRef};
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

/// `mask.erase` DAG 文書（`mask.erase(in0, mask.color_range(in0))`）。
fn m21_mask_erase_graph(opacity: f64, out_fmt: Option<&str>) -> Graph {
    use kura_engine::doc::{Node, NodeId, PortRef};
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

/// B19（M21 段 3。docs/editing.md §21.4・§21.7・roadmap M21 完了条件）：
/// マスク付き調整（`layer.blend`＋`mask.color_range`＋`mask.refine`）・`mask.fill`・`mask.erase` の DAG レシピを
/// 異なる大きさ・形式（JPEG `Rgb8` 64×48・PNG `Rgba8` 48×64・PNG `Gray8` 40×32・PNG `Rgb16` 56×40・
/// Display P3 ICC 付き PNG `Rgb8` 72×48）の 5 アイテムへ一括適用し、次を確認する：
/// 1. エディタ文書（外す 0 入力レイヤー付き）から `recipes::create_from_editor` で保存・一覧取得・`.kurarecipe` 往復ができる。
/// 2. E4：上書き・別名・既存マスク編集済みアイテムのヘッドへの連結・一括 Undo で全件がエディタ保存と BLAKE3 バイト完全一致する。
/// 3. Display P3 ICC が保存後も保持され、スレッド数（1 vs 4）に依らず決定的に一致する。
#[test]
fn b19_m21_mask_recipes_match_editor_e4() {
    use kura_engine::doc::{Node, NodeId, PortRef};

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

    // 1. エディタ文書（0 入力 blank + paint 層を後段に持つ）からマスク付き調整だけ残してレシピ保存（Recipe::from_doc の未到達剪定通し）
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
    // NodeId(6) だけ外しても未到達の 0 入力 NodeId(5) が自動剪定され、4 ノードのクリーンな DAG レシピになる
    let keep = [NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5)];
    let rec_adj = super::recipes::create_from_editor(
        env.lib.db(),
        &rt,
        "M21 マスク調整",
        "色域＋整え＋露出",
        super::recipes::EditorPick {
            graph: &editor_doc,
            keep: &keep,
            with_format: false,
            bindings: Vec::new(),
            pre_steps: Vec::new(),
        },
    )
    .unwrap();
    let list_rows = env.lib.db().read(super::recipes::list).unwrap();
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
    // .kurarecipe 書き出し・再読み込み往復
    let exported = super::recipes::export(env.lib.db(), &rt, rec_adj).unwrap();
    let (reimported, notes) = super::recipes::import(env.lib.db(), &rt, &exported).unwrap();
    assert!(notes.is_empty());
    assert_eq!(
        super::recipes::get(env.lib.db(), &rt, rec_adj)
            .unwrap()
            .recipe,
        super::recipes::get(env.lib.db(), &rt, reimported)
            .unwrap()
            .recipe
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
        assert_eq!(
            batch_hash,
            editor_save_hash_ext(bytes, ext, &graph_adj),
            "{name}: マスク付き調整レシピが E4 違反"
        );
    }
    // Display P3 ICC が保存後も保持される
    let Value::Image(p3_out) = sheet_value(&env, items[4].0) else {
        panic!("画像ではありません")
    };
    assert_eq!(p3_out.meta.icc.as_deref(), Some(&p3));

    // 一括 Undo で全 5 件が元へ戻る
    assert_done(&undo_and_wait(&env, job_adj.id));
    for &(id, orig_hash, name, _, _) in &items {
        assert_eq!(head(&env.lib, id).hash, orig_hash, "{name}: Undo 不一致");
    }

    // 2. mask.fill レシピ（上書き・全 5 形式、E4 バイト一致）
    let graph_fill = m21_mask_fill_graph([220, 60, 40, 200], 0.85, "over", None);
    let rec_fill = env.recipe("M21 マスク塗り", &graph_fill, Vec::new());
    let job_fill = env.run(rec_fill, &ids, BatchMode::Overwrite);
    assert_done(&job_fill);
    for &(id, orig_hash, name, ext, bytes) in &items {
        let batch_hash = head(&env.lib, id).hash;
        assert_ne!(batch_hash, orig_hash, "{name}: mask.fill で変化なし");
        assert_eq!(
            batch_hash,
            editor_save_hash_ext(bytes, ext, &graph_fill),
            "{name}: mask.fill が E4 違反"
        );
    }
    assert_done(&undo_and_wait(&env, job_fill.id));

    // 3. mask.erase レシピ（出力 PNG 指定の別名保存：JPEG を含む全 5 アイテムで E4 バイト一致）
    let graph_erase = m21_mask_erase_graph(0.9, Some("png"));
    let rec_erase = env.recipe("M21 マスク消し", &graph_erase, Vec::new());
    let save_as = BatchMode::SaveAs {
        name: super::batch::DEFAULT_SAVE_AS_NAME.into(),
    };
    let job_erase = env.run(rec_erase, &ids, save_as);
    assert_done(&job_erase);
    for (row, &(_, orig_hash, name, ext, bytes)) in env.rows(job_erase.id).iter().zip(&items) {
        assert_eq!(row.1, "saved", "{name}: {row:?}");
        assert_eq!(
            head(&env.lib, row.0).hash,
            orig_hash,
            "{name}: 元が変わった"
        );
        let out_id = row.4.unwrap();
        assert_eq!(
            head(&env.lib, out_id).hash,
            editor_save_hash_ext(bytes, ext, &graph_erase),
            "{name}: mask.erase 別名保存が E4 違反"
        );
    }

    // 4. 既存マスク付き調整済みアイテムへ別のマスク付き調整レシピを末尾に連結する（compose + E4 一致）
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
    let job_comp = env.run(rec_adj, &[items[1].0], BatchMode::Overwrite);
    assert_done(&job_comp);
    let combined = kura_engine::doc::compose(&pre_masked, &graph_adj).unwrap();
    assert_eq!(
        head(&env.lib, items[1].0).hash,
        editor_save_hash_ext(items[1].4, items[1].3, &combined),
        "マスク編集済みアイテムへのマスクレシピの末尾への連結が E4 違反"
    );

    // 5. スレッド数非依存決定性（1 vs 4 スレッド）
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

/// C7（M21 段 3。docs/editing.md §21.4・§21.7）：
/// 1. `mask.erase`・`mask.fill`（有彩色）・マスク付き色調整（`adjust.hsl(colorize)`）による形式拡張が
///    `precheck.disk.new_bytes` に正しく反映される（`Gray8 → GrayA8` 2 倍、`Gray8 → Rgb8` 3 倍）。
/// 2. `mask.erase(opacity=1)`・`mask.fill(replace, 半透明)` の JPEG 保存で `Loss::Alpha` が事前警告され実保存は
///    `Unsupported` 失敗、恒等 `mask.erase(opacity=0)`・`mask.fill(over)` は `Loss::Alpha` なしで保存成功する。
/// 3. `mask.wand(contiguous=true)`・`mask.refine(feather=120)`・大頂点 `mask.shape(path)` の `Op::work_bytes` が
///    `precheck.memory_peak` に乗り、狭い予算での `TooLarge` 予測が実一括結果と一致する。
/// 4. `Lift::None` のマスク系レシピは音声・アニメ GIF（`Frames`）を `NotApplicable` スキップと予測し実結果と一致する。
#[test]
fn c7_m21_precheck_mask_widening_alpha_loss_and_work_bytes() {
    use kura_engine::doc::{Node, NodeId, PortRef};
    use kura_engine::geom::IPoint;
    use kura_engine::paint::FixedPointList;

    // 1. 形式拡張（Gray8）と JPEG の Loss::Alpha
    let env = BatchEnv::new();
    let gray_bytes = gradient_png(64, 64, PixelFormat::Gray8, [0, 0, 0], None);
    let jpg_bytes = gradient_jpeg(64, 64, [0, 0, 0]);
    let (gray_id, _) = add_item(&env.lib, &gray_bytes, "png", "グレー");
    let (jpg_id, _) = add_item(&env.lib, &jpg_bytes, "jpg", "JPEG");

    let r_erase_id = env.recipe("消し恒等", &m21_mask_erase_graph(0.0, None), Vec::new());
    let r_erase_on = env.recipe("消し実行", &m21_mask_erase_graph(1.0, None), Vec::new());
    let r_fill_color = env.recipe(
        "赤塗りover",
        &m21_mask_fill_graph([255, 0, 0, 128], 1.0, "over", None),
        Vec::new(),
    );
    let r_fill_replace_alpha = env.recipe(
        "半透明replace",
        &m21_mask_fill_graph([128, 128, 128, 128], 1.0, "replace", None),
        Vec::new(),
    );
    let r_masked_colorize = env.recipe(
        "マスク着色",
        &m21_masked_adjust_graph(
            "adjust.hsl",
            json!({ "mode": "colorize", "colorHue": 200.0, "colorSaturation": 50.0 }),
        ),
        Vec::new(),
    );

    let p_gray_id = precheck_of(
        &env,
        RecipeSource::Recipe(r_erase_id),
        &[gray_id],
        BatchMode::Overwrite,
        false,
    );
    let p_gray_erase = precheck_of(
        &env,
        RecipeSource::Recipe(r_erase_on),
        &[gray_id],
        BatchMode::Overwrite,
        false,
    );
    let p_gray_fill = precheck_of(
        &env,
        RecipeSource::Recipe(r_fill_color),
        &[gray_id],
        BatchMode::Overwrite,
        false,
    );
    let p_gray_colorize = precheck_of(
        &env,
        RecipeSource::Recipe(r_masked_colorize),
        &[gray_id],
        BatchMode::Overwrite,
        false,
    );
    assert_eq!(
        p_gray_erase.disk.new_bytes,
        p_gray_id.disk.new_bytes * 2,
        "mask.erase の Gray8 → GrayA8（2 倍）がディスク見積もりに反映されること"
    );
    assert_eq!(
        p_gray_fill.disk.new_bytes,
        p_gray_id.disk.new_bytes * 3,
        "有彩色 mask.fill の Gray8 → Rgb8（3 倍）がディスク見積もりに反映されること"
    );
    assert_eq!(
        p_gray_colorize.disk.new_bytes,
        p_gray_id.disk.new_bytes * 3,
        "マスク付き着色の Gray8 → Rgb8（3 倍）がディスク見積もりに反映されること"
    );

    // JPEG への Loss::Alpha 予測と実実行一致
    let p_jpg_erase = precheck_of(
        &env,
        RecipeSource::Recipe(r_erase_on),
        &[jpg_id],
        BatchMode::Overwrite,
        false,
    );
    assert!(
        p_jpg_erase
            .losses
            .iter()
            .any(|l| l.loss == Loss::Alpha && l.items == vec![jpg_id]),
        "mask.erase + JPEG で Loss::Alpha が警告されること: {p_jpg_erase:#?}"
    );
    let job_jpg_erase = env.run(r_erase_on, &[jpg_id], BatchMode::Overwrite);
    assert_eq!(
        outcomes(&env, job_jpg_erase.id)[&jpg_id],
        ("failed".into(), Some("Unsupported".into()))
    );

    let p_jpg_rep = precheck_of(
        &env,
        RecipeSource::Recipe(r_fill_replace_alpha),
        &[jpg_id],
        BatchMode::Overwrite,
        false,
    );
    assert!(
        p_jpg_rep
            .losses
            .iter()
            .any(|l| l.loss == Loss::Alpha && l.items == vec![jpg_id]),
        "mask.fill(replace 半透明) + JPEG で Loss::Alpha が警告されること: {p_jpg_rep:#?}"
    );
    let job_jpg_rep = env.run(r_fill_replace_alpha, &[jpg_id], BatchMode::Overwrite);
    assert_eq!(
        outcomes(&env, job_jpg_rep.id)[&jpg_id],
        ("failed".into(), Some("Unsupported".into()))
    );

    // 恒等 mask.erase(0) と mask.fill(over) は JPEG で Loss::Alpha なし＆保存成功
    let p_jpg_id = precheck_of(
        &env,
        RecipeSource::Recipe(r_erase_id),
        &[jpg_id],
        BatchMode::Overwrite,
        false,
    );
    assert!(p_jpg_id.losses.iter().all(|l| l.loss != Loss::Alpha));
    let p_jpg_over = precheck_of(
        &env,
        RecipeSource::Recipe(r_fill_color),
        &[jpg_id],
        BatchMode::Overwrite,
        false,
    );
    assert!(p_jpg_over.losses.iter().all(|l| l.loss != Loss::Alpha));
    let job_jpg_over = env.run(r_fill_color, &[jpg_id], BatchMode::Overwrite);
    assert_eq!(env.rows(job_jpg_over.id)[0].1, "saved");

    // 2. mask.wand / mask.refine / 大頂点 mask.shape(path) の work_bytes 反映と狭予算 TooLarge 一致
    let big_png = gradient_png(320, 240, PixelFormat::Rgb8, [0, 0, 0], None);
    let probe = BatchEnv::with_runtime(None, Some(2));
    let (big_id, _) = add_item(&probe.lib, &big_png, "png", "大画像");

    let g_exp = doc(&[("adjust.exposure", json!({ "ev": 0.4 }))], None);
    // mask.wand(contiguous=true) をマスクにした mask.fill
    let mut g_wand = Graph::new_single();
    g_wand.nodes = vec![
        Node {
            id: NodeId(1),
            op: "mask.wand".into(),
            v: 1,
            params: json!({ "at": { "x": 100, "y": 100 }, "tolerance": 30, "contiguous": true }),
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 1,
            enabled: true,
            meta: None,
        },
        Node {
            id: NodeId(2),
            op: "mask.fill".into(),
            v: 1,
            params: json!({ "color": [255, 0, 0, 255], "opacity": 0.5, "blend": "over" }),
            inputs: vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: NodeId(1) },
            ],
            seed: 2,
            enabled: true,
            meta: None,
        },
    ];
    g_wand.outputs[0].from = PortRef::Node { id: NodeId(2) };
    g_wand.next_id = 3;

    // 大半径 mask.refine(feather=120) を含むマスク塗り
    let mut g_refine = Graph::new_single();
    g_refine.nodes = vec![
        Node {
            id: NodeId(1),
            op: "mask.color_range".into(),
            v: 1,
            params: json!({ "color": [128, 128, 128], "tolerance": 60, "softness": 10 }),
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 1,
            enabled: true,
            meta: None,
        },
        Node {
            id: NodeId(2),
            op: "mask.refine".into(),
            v: 1,
            params: json!({ "morph": 0, "feather": 120.0, "invert": false }),
            inputs: vec![PortRef::Node { id: NodeId(1) }],
            seed: 2,
            enabled: true,
            meta: None,
        },
        Node {
            id: NodeId(3),
            op: "mask.fill".into(),
            v: 1,
            params: json!({ "color": [0, 200, 100, 255], "opacity": 0.5, "blend": "over" }),
            inputs: vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: NodeId(2) },
            ],
            seed: 3,
            enabled: true,
            meta: None,
        },
    ];
    g_refine.outputs[0].from = PortRef::Node { id: NodeId(3) };
    g_refine.next_id = 4;

    // 大頂点（20,000 頂点）mask.shape(path) を含むマスク塗り
    let pts: Vec<IPoint> = (0..20_000i64)
        .map(|i| IPoint {
            x: (10 + (i % 200)) * 256,
            y: (10 + ((i / 200) % 200)) * 256,
        })
        .collect();
    let encoded_path = serde_json::to_value(FixedPointList(pts)).unwrap();
    let mut g_path = Graph::new_single();
    g_path.nodes = vec![
        Node {
            id: NodeId(1),
            op: "mask.shape".into(),
            v: 1,
            params: json!({
                "kind": "path",
                "path": [encoded_path],
                "fillRule": "nonzero",
                "antialias": true,
                "format": "gray8"
            }),
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 1,
            enabled: true,
            meta: None,
        },
        Node {
            id: NodeId(2),
            op: "mask.fill".into(),
            v: 1,
            params: json!({ "color": [0, 100, 240, 255], "opacity": 0.5, "blend": "over" }),
            inputs: vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: NodeId(1) },
            ],
            seed: 2,
            enabled: true,
            meta: None,
        },
    ];
    g_path.outputs[0].from = PortRef::Node { id: NodeId(2) };
    g_path.next_id = 3;

    let r_exp = probe.recipe("露光", &g_exp, Vec::new());
    let r_wand = probe.recipe("自動選択塗り", &g_wand, Vec::new());
    let r_ref = probe.recipe("大ぼかし整え塗り", &g_refine, Vec::new());
    let r_path = probe.recipe("大頂点パス塗り", &g_path, Vec::new());

    let p_exp = precheck_of(
        &probe,
        RecipeSource::Recipe(r_exp),
        &[big_id],
        BatchMode::Overwrite,
        false,
    );
    let p_wand = precheck_of(
        &probe,
        RecipeSource::Recipe(r_wand),
        &[big_id],
        BatchMode::Overwrite,
        false,
    );
    let p_ref = precheck_of(
        &probe,
        RecipeSource::Recipe(r_ref),
        &[big_id],
        BatchMode::Overwrite,
        false,
    );
    let p_path = precheck_of(
        &probe,
        RecipeSource::Recipe(r_path),
        &[big_id],
        BatchMode::Overwrite,
        false,
    );
    assert!(
        p_wand.memory_peak > p_exp.memory_peak,
        "mask.wand の work_bytes が見積もりに載っていない: wand={} vs exp={}",
        p_wand.memory_peak,
        p_exp.memory_peak
    );
    assert!(
        p_ref.memory_peak > p_exp.memory_peak,
        "mask.refine(120) の work_bytes が見積もりに載っていない: ref={} vs exp={}",
        p_ref.memory_peak,
        p_exp.memory_peak
    );
    assert!(
        p_path.memory_peak > p_exp.memory_peak,
        "大頂点 mask.shape(path) の work_bytes が見積もりに載っていない: path={} vs exp={}",
        p_path.memory_peak,
        p_exp.memory_peak
    );

    let min_heavy = p_wand
        .memory_peak
        .min(p_ref.memory_peak)
        .min(p_path.memory_peak);
    assert!(min_heavy > p_exp.memory_peak + 1024);
    let tight_budget = p_exp.memory_peak + (min_heavy - p_exp.memory_peak) / 2;
    let tight = BatchEnv::with_runtime(Some(tight_budget), Some(2));
    let (tight_img, _) = add_item(&tight.lib, &big_png, "png", "予算確認");
    let tr_exp = tight.recipe("露光", &g_exp, Vec::new());
    let tr_wand = tight.recipe("自動選択", &g_wand, Vec::new());
    let tr_ref = tight.recipe("整え", &g_refine, Vec::new());
    let tr_path = tight.recipe("パス", &g_path, Vec::new());

    for (name, rec, expect_too_large) in [
        ("exposure", tr_exp, false),
        ("mask.wand", tr_wand, true),
        ("mask.refine", tr_ref, true),
        ("mask.shape(path)", tr_path, true),
    ] {
        let p = precheck_of(
            &tight,
            RecipeSource::Recipe(rec),
            &[tight_img],
            BatchMode::Overwrite,
            false,
        );
        if expect_too_large {
            assert!(p.apply.is_empty(), "{name}: {p:#?}");
            assert_eq!(
                (p.skips[0].state.as_str(), p.skips[0].code.as_str()),
                ("failed", "TooLarge"),
                "{name}: {p:#?}"
            );
        } else {
            assert_eq!(p.apply, vec![tight_img], "{name}: {p:#?}");
        }
        let job = tight.run(rec, &[tight_img], BatchMode::Overwrite);
        assert_done(&job);
        assert_eq!(
            outcomes(&tight, job.id),
            predicted(&p),
            "{name}: 事前チェックと実結果が一致しない"
        );
    }

    // 3. Audio / Frames への NotApplicable スキップ予測と実結果一致
    let (still, _) = env.png(91);
    let anim = anim_gif(&env);
    let wav = noise_file(&CodecSet::pinned(), "wav", 2, 4_000, 92);
    let (sound, _) = add_audio(&env.lib, &wav, "wav", "音声");
    let mix = [still, anim, sound];
    let r_masked_exp = env.recipe(
        "マスク露出",
        &m21_masked_adjust_graph("adjust.exposure", json!({ "ev": 0.4 })),
        Vec::new(),
    );
    let p_mix = precheck_of(
        &env,
        RecipeSource::Recipe(r_masked_exp),
        &mix,
        BatchMode::Overwrite,
        false,
    );
    assert_eq!(p_mix.apply, vec![still]);
    let pred_mix = predicted(&p_mix);
    assert_eq!(
        pred_mix[&anim],
        ("skipped".into(), Some("NotApplicable".into()))
    );
    assert_eq!(
        pred_mix[&sound],
        ("skipped".into(), Some("NotApplicable".into()))
    );
    let job_mix = env.run(r_masked_exp, &mix, BatchMode::Overwrite);
    assert_done(&job_mix);
    assert_eq!(outcomes(&env, job_mix.id), pred_mix);

    assert_consistent(&probe.lib);
    assert_consistent(&tight.lib);
    assert_consistent(&env.lib);
}

// ===== M32a：v1 後方互換・ML バッチ実体化＆行スコープピン・audio.silence 有界ストリーミング =====

struct FakeBatchMlProvider {
    calls: Arc<AtomicUsize>,
    outcome: Mutex<Box<dyn Fn(u32, u32) -> crate::ml_worker::MlMaskOutcome + Send>>,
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
                let px =
                    kura_engine::value::Raster::from_rows(w, h, PixelFormat::Gray8, None, &pixels)
                        .unwrap();
                let val = Value::Image(Arc::new(kura_engine::value::Image {
                    px,
                    meta: kura_engine::value::ImageMeta::default(),
                }));
                let png_bytes = CodecSet::pinned()
                    .encode_bytes(&val, "png", &json!({}), &NoMonitor)
                    .unwrap()
                    .0;
                crate::ml_worker::MlMaskOutcome::Generated(crate::ml_worker::MlGeneratedMask {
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

    fn empty() -> Self {
        Self {
            calls: Arc::new(AtomicUsize::new(0)),
            outcome: Mutex::new(Box::new(|_, _| crate::ml_worker::MlMaskOutcome::Empty)),
        }
    }
}

impl crate::ml_worker::MlMaskProvider for FakeBatchMlProvider {
    fn generate_mask(
        &self,
        req: crate::ml_worker::MlMaskRequest,
        _mon: &dyn Monitor,
    ) -> std::result::Result<crate::ml_worker::MlMaskOutcome, crate::ml_worker::MlWorkerError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let f = self.outcome.lock().unwrap();
        Ok(f(req.width, req.height))
    }
}

fn write_wav_header(w: &mut impl std::io::Write, rate: u32, frames: u64) {
    let channels: u16 = 2;
    let bits: u16 = 32;
    let block_align: u16 = channels * (bits / 8);
    let byte_rate: u32 = rate * u32::from(block_align);
    let data_bytes: u32 = u32::try_from(frames * u64::from(block_align)).unwrap();
    let riff_size: u32 = 36 + data_bytes;
    w.write_all(b"RIFF").unwrap();
    w.write_all(&riff_size.to_le_bytes()).unwrap();
    w.write_all(b"WAVE").unwrap();
    w.write_all(b"fmt ").unwrap();
    w.write_all(&16u32.to_le_bytes()).unwrap();
    w.write_all(&3u16.to_le_bytes()).unwrap(); // IEEE float
    w.write_all(&channels.to_le_bytes()).unwrap();
    w.write_all(&rate.to_le_bytes()).unwrap();
    w.write_all(&byte_rate.to_le_bytes()).unwrap();
    w.write_all(&block_align.to_le_bytes()).unwrap();
    w.write_all(&bits.to_le_bytes()).unwrap();
    w.write_all(b"data").unwrap();
    w.write_all(&data_bytes.to_le_bytes()).unwrap();
}

fn write_wav_samples(
    samples_lr: &[[f32; 2]],
    rate: u32,
) -> (tempfile::TempDir, std::path::PathBuf) {
    use std::io::{BufWriter, Write};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("in.wav");
    let mut writer = BufWriter::new(std::fs::File::create(&path).unwrap());
    write_wav_header(&mut writer, rate, samples_lr.len() as u64);
    for &[l, r] in samples_lr {
        writer.write_all(&l.to_le_bytes()).unwrap();
        writer.write_all(&r.to_le_bytes()).unwrap();
    }
    writer.flush().unwrap();
    (dir, path)
}

#[test]
fn batch_input_v1_backward_compat_deserializes_and_extracts_roots() {
    let digest = Digest([0x42; 32]);
    let v1_json = serde_json::json!({
        "v": 1,
        "recipe": {
            "doc": digest,
            "name": "旧レシピ",
            "bindings": []
        },
        "mode": { "type": "overwrite" },
        "includeDrafts": false
    })
    .to_string();
    assert_eq!(super::batch::roots_of_input(&v1_json), Some(digest));

    // v: 1 ジョブが実際に実行できること（ML/pre_steps なし）
    let env = BatchEnv::new();
    let (item, _) = env.png(101);
    let rec = env.recipe("通常反転", &doc(&[flip("horizontal")], None), Vec::new());
    let p = precheck_of(
        &env,
        RecipeSource::Recipe(rec),
        &[item],
        BatchMode::Overwrite,
        false,
    );
    assert_eq!(p.apply, vec![item]);
    let job = env.run(rec, &[item], BatchMode::Overwrite);
    assert_done(&job);
    let input_json: String = env
        .lib
        .db()
        .read(|c| {
            c.query_row("SELECT input_json FROM jobs WHERE id = ?1", [job.id], |r| {
                r.get(0)
            })
            .map_err(Into::into)
        })
        .unwrap();
    let parsed: Json = serde_json::from_str(&input_json).unwrap();
    assert_eq!(
        parsed["v"],
        json!(1),
        "拡張なしレシピは互換のため v: 1 で投入する"
    );
    assert_consistent(&env.lib);
}

#[test]
fn ml_batch_cache_reuse_row_scoped_pins_and_precheck() {
    use super::starter_recipes;

    let (provider, calls) = FakeBatchMlProvider::fixed_box();
    type CommitPins = (i64, Vec<(i64, i64)>);
    let seen_pins_at_commit: Arc<Mutex<Vec<CommitPins>>> = Arc::default();
    let seen_clone = seen_pins_at_commit.clone();
    let hook: CommitHook = Arc::new(move |lib, _engine, item| {
        let rows: Vec<(i64, i64)> = lib
            .db()
            .read(|c| {
                let mut stmt = c.prepare(
                    "SELECT row_ord, blob_id FROM edit_job_blobs ORDER BY row_ord, blob_id",
                )?;
                let out = stmt
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(out)
            })
            .unwrap();
        seen_clone.lock().unwrap().push((item, rows));
    });
    let env = BatchEnv::with_ml(
        Arc::new(provider),
        Hooks {
            commit: Some(hook),
            ..Hooks::default()
        },
        None,
    );

    // 同一画素（tEXt チャンク違いでファイルハッシュのみ別）の 2 アイテムを追加（edit_ml_assets キャッシュ再利用を検証）
    let (item_a, png_a) = env.png(201);
    let png_b = {
        // PNG 末尾 IEND (12B) の直前に tEXt チャンクを挿して画素不変のまま別ファイルハッシュにする
        let mut out = Vec::with_capacity(png_a.len() + 20);
        let split = png_a.len() - 12;
        out.extend_from_slice(&png_a[..split]);
        let chunk_data = b"k\0v";
        out.extend_from_slice(&(chunk_data.len() as u32).to_be_bytes());
        out.extend_from_slice(b"tEXt");
        out.extend_from_slice(chunk_data);
        out.extend_from_slice(&0u32.to_be_bytes()); // 固定段デコーダは tEXt を読み飛ばすか再符号化？→ 念のため CRC も計算
        // 末尾の CRC32 を計算して上書き
        let crc_start = out.len() - 4 - chunk_data.len() - 4;
        let mut crc = 0xffff_ffffu32;
        for &b in &out[crc_start..out.len() - 4] {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
        let crc = !crc;
        let len = out.len();
        out[len - 4..].copy_from_slice(&crc.to_be_bytes());
        out.extend_from_slice(&png_a[split..]);
        out
    };
    let (item_b, _) = add_item(&env.lib, &png_b, "png", "コピー");
    let wav = noise_file(&CodecSet::pinned(), "wav", 2, 4_000, 202);
    let (audio, _) = add_audio(&env.lib, &wav, "wav", "音声");

    // スターター subject-cutout-trim-png を取り込む
    let rt = env.engine.runtime().unwrap().clone();
    let summary =
        starter_recipes::import_starter(env.lib.db(), &rt, "subject-cutout-trim-png").unwrap();
    assert_eq!(summary.ml_inputs.len(), 1);

    // precheck：静止画は Apply + MlInference note、音声は Skip(NotApplicable)
    let p = precheck_of(
        &env,
        RecipeSource::Recipe(summary.id),
        &[item_a, item_b, audio],
        BatchMode::Overwrite,
        false,
    );
    assert_eq!(p.apply, vec![item_a, item_b]);
    assert_eq!(
        predicted(&p)[&audio],
        ("skipped".into(), Some("NotApplicable".into()))
    );

    // 実行：同一内容 2 件で ML ワーカーは 1 回だけ呼ばれる
    let job = env.run(summary.id, &[item_a, item_b], BatchMode::Overwrite);
    assert_done(&job);
    let job_rows = env.rows(job.id);
    assert_eq!(job_rows.len(), 2);
    assert!(
        job_rows
            .iter()
            .all(|r| r.1 == "saved" || r.1 == "unchanged" || r.1 == "existing"),
        "{job_rows:?}"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "edit_ml_assets キャッシュ再利用で推論 1 回"
    );

    // 書き込まれた BatchInput は v: 2 かつ mlInputs を持つ
    let input_json: String = env
        .lib
        .db()
        .read(|c| {
            c.query_row("SELECT input_json FROM jobs WHERE id = ?1", [job.id], |r| {
                r.get(0)
            })
            .map_err(Into::into)
        })
        .unwrap();
    let parsed: Json = serde_json::from_str(&input_json).unwrap();
    assert_eq!(parsed["v"], json!(2));
    assert_eq!(parsed["recipe"]["mlInputs"].as_array().unwrap().len(), 1);

    // 行コミット時の edit_job_blobs に row_ord >= 0 の行スコープピンが記録されていたこと・完了後は残存 0 件であること
    assert!(!seen_pins_at_commit.lock().unwrap().is_empty());
    let leftover_pins: i64 = count(&env.lib, "SELECT count(*) FROM edit_job_blobs");
    assert_eq!(leftover_pins, 0);

    // 本番ヘルパ release_batch_row_blobs が兄弟行 (row_ord=1) と単発保存 (-1) と edit_ml_assets キャッシュを保全すること
    let (blob_id,): (i64,) = env
        .lib
        .db()
        .read(|c| {
            c.query_row("SELECT blob_id FROM edit_ml_assets LIMIT 1", [], |r| {
                Ok((r.get(0)?,))
            })
            .map_err(Into::into)
        })
        .unwrap();
    let ml_assets_before: i64 = count(&env.lib, "SELECT count(*) FROM edit_ml_assets");
    env.lib
        .db()
        .write(move |tx| {
            tx.execute(
                "INSERT INTO edit_job_blobs (job_id, row_ord, blob_id) VALUES (?1, -1, ?2), (?1, 0, ?2), (?1, 1, ?2)",
                params![job.id, blob_id],
            )?;
            Ok(())
        })
        .unwrap();
    super::batch::release_batch_row_blobs(&env.lib, job.id, 0, Vec::new());
    let remaining_ords: Vec<i64> = env
        .lib
        .db()
        .read(|c| {
            let mut stmt =
                c.prepare("SELECT row_ord FROM edit_job_blobs WHERE job_id = ?1 ORDER BY row_ord")?;
            Ok(stmt
                .query_map([job.id], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .unwrap();
    assert_eq!(remaining_ords, vec![-1, 1]);
    assert_eq!(
        count(&env.lib, "SELECT count(*) FROM edit_ml_assets"),
        ml_assets_before,
        "release_batch_row_blobs は一時停止・再試行に備えて edit_ml_assets を消さないこと"
    );
    // canceled_while_idle が row_ord >= 0 の残骸を清掃しつつ -1 ピンを保全すること
    let handler = super::batch::BatchHandler::new(env.engine.clone());
    env.lib
        .db()
        .write(move |tx| handler.canceled_while_idle(tx, job.id, "{}"))
        .unwrap();
    let after_cancel_ords: Vec<i64> = env
        .lib
        .db()
        .read(|c| {
            let mut stmt =
                c.prepare("SELECT row_ord FROM edit_job_blobs WHERE job_id = ?1 ORDER BY row_ord")?;
            Ok(stmt
                .query_map([job.id], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .unwrap();
    assert_eq!(after_cancel_ords, vec![-1]);
    env.lib
        .db()
        .write(move |tx| {
            tx.execute("DELETE FROM edit_job_blobs WHERE job_id = ?1", [job.id])?;
            Ok(())
        })
        .unwrap();

    // 空マスク（Empty）は NotApplicable で安全にスキップし、バッチ自体は完了する
    let env_empty = BatchEnv::with_ml(
        Arc::new(FakeBatchMlProvider::empty()),
        Hooks::default(),
        None,
    );
    let (empty_item, _) = env_empty.png(203);
    let rt_empty = env_empty.engine.runtime().unwrap().clone();
    let empty_rec =
        starter_recipes::import_starter(env_empty.lib.db(), &rt_empty, "subject-cutout-trim-png")
            .unwrap();
    let empty_job = env_empty.run(empty_rec.id, &[empty_item], BatchMode::Overwrite);
    assert_done(&empty_job);
    assert_eq!(
        outcomes(&env_empty, empty_job.id)[&empty_item],
        ("skipped".into(), Some("NotApplicable".into()))
    );

    assert_consistent(&env.lib);
    assert_consistent(&env_empty.lib);
}

#[test]
fn audio_trim_silence_batch_trims_passthrough_all_silent_and_streams_large_wav() {
    use super::starter_recipes;

    // save_stream_tests と同様、ogg エンコーダ＋audio.normalize＋audio.limit の見積は既定 64 MiB をわずかに超えるため 256 MiB を与える
    let env = BatchEnv::with_runtime(Some(256 << 20), Some(1));
    let rt = env.engine.runtime().unwrap().clone();
    let summary =
        starter_recipes::import_starter(env.lib.db(), &rt, "audio-trim-lufs14-ogg").unwrap();
    assert_eq!(summary.pre_steps.len(), 1);

    let rate = 48_000u32;
    // 1. 前後に 0.5 秒の無音＋中央 1 秒のトーン（トリムされる）
    let mut trimmed_samples = Vec::with_capacity(rate as usize * 2);
    trimmed_samples.extend(std::iter::repeat_n([0.0f32, 0.0f32], (rate / 2) as usize));
    for i in 0..rate {
        let v = (2.0 * std::f32::consts::PI * 440.0 * (i as f32) / (rate as f32)).sin() * 0.25;
        trimmed_samples.push([v, v]);
    }
    trimmed_samples.extend(std::iter::repeat_n([0.0f32, 0.0f32], (rate / 2) as usize));
    let (_d1, p1) = write_wav_samples(&trimmed_samples, rate);
    let (item_trim, _) = add_audio(&env.lib, &std::fs::read(&p1).unwrap(), "wav", "前後無音");

    // 2. 全区間トーン（NoChange：audio.trim を挿入せず素通し）
    let tone_samples: Vec<[f32; 2]> = (0..rate)
        .map(|i| {
            let v = (2.0 * std::f32::consts::PI * 440.0 * (i as f32) / (rate as f32)).sin() * 0.25;
            [v, v]
        })
        .collect();
    let (_d2, p2) = write_wav_samples(&tone_samples, rate);
    let (item_nochange, _) = add_audio(&env.lib, &std::fs::read(&p2).unwrap(), "wav", "無音なし");

    // 3. 全区間無音（AllSilent：バッチ全体を失敗させず当該行のみスキップ）
    let silent_samples = vec![[0.0f32, 0.0f32]; rate as usize];
    let (_d3, p3) = write_wav_samples(&silent_samples, rate);
    let (item_silent, _) = add_audio(&env.lib, &std::fs::read(&p3).unwrap(), "wav", "全無音");

    let job = env.run(
        summary.id,
        &[item_trim, item_nochange, item_silent],
        BatchMode::Overwrite,
    );
    assert_done(&job);
    let out = outcomes(&env, job.id);
    let msgs: Vec<(i64, String, Option<String>, Option<String>)> = env
        .lib
        .db()
        .read(|c| {
            let mut stmt = c.prepare(
                "SELECT item_id, state, code, message FROM batch_items WHERE job_id = ?1 ORDER BY ord",
            )?;
            Ok(stmt
                .query_map([job.id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .unwrap();
    assert_eq!(out[&item_trim], ("適用する".into(), None), "{msgs:?}");
    assert_eq!(out[&item_nochange], ("適用する".into(), None));
    assert_eq!(
        out[&item_silent],
        ("skipped".into(), Some("AllSilent".into()))
    );

    // トリム行は元 (2000ms) より短く Ogg 出力され、NoChange 行は約 1000ms を維持
    let head_trim = head(&env.lib, item_trim);
    let head_nochange = head(&env.lib, item_nochange);
    let dur_trim: i64 = env
        .lib
        .db()
        .read(|c| {
            c.query_row(
                "SELECT duration_ms FROM item_versions WHERE item_id = ?1 AND version = ?2",
                params![item_trim, head_trim.version],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .unwrap();
    let dur_nochange: i64 = env
        .lib
        .db()
        .read(|c| {
            c.query_row(
                "SELECT duration_ms FROM item_versions WHERE item_id = ?1 AND version = ?2",
                params![item_nochange, head_nochange.version],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .unwrap();
    assert!(
        dur_trim < 1_300 && dur_trim > 900,
        "unexpected dur_trim={dur_trim}"
    );
    assert!(
        (dur_nochange - 1_000).abs() <= 20,
        "unexpected dur_nochange={dur_nochange}"
    );
    let trim_rec: String = env
        .lib
        .db()
        .read(|c| {
            c.query_row(
                "SELECT record FROM item_versions WHERE item_id = ?1 AND version = ?2",
                params![item_trim, head_trim.version],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .unwrap();
    assert!(trim_rec.contains("\"trimmed\""), "{trim_rec}");
    let nochange_rec: String = env
        .lib
        .db()
        .read(|c| {
            c.query_row(
                "SELECT record FROM item_versions WHERE item_id = ?1 AND version = ?2",
                params![item_nochange, head_nochange.version],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .unwrap();
    assert!(nochange_rec.contains("\"noChange\""), "{nochange_rec}");

    // 4. 32 MiB 超の長い WAV（約 38.4 MiB float32 stereo ≈ 100 秒 @ 48 kHz）を 96 MiB 予算でストリーミング実行
    //    （ogg＋normalize＋limit の固定ストリーミング窓見積 ~69 MiB は通り、全量展開は行わず終了後使用量 0 B へ戻る）
    let tight = BatchEnv::with_runtime(Some(256 << 20), Some(1));
    let tight_rt = tight.engine.runtime().unwrap().clone();
    let tight_rec =
        starter_recipes::import_starter(tight.lib.db(), &tight_rt, "audio-trim-lufs14-ogg")
            .unwrap();
    let total_frames = 4_800_000usize; // 4_800_000 * 2 * 4 = 38.4 MiB (> 32 MiB)
    let dir_big = tempfile::tempdir().unwrap();
    let path_big = dir_big.path().join("big.wav");
    {
        use std::io::{BufWriter, Write};

        let mut writer = BufWriter::new(std::fs::File::create(&path_big).unwrap());
        write_wav_header(&mut writer, rate, total_frames as u64);
        let pad = rate as usize / 2;
        for _ in 0..pad {
            writer.write_all(&0.0f32.to_le_bytes()).unwrap();
            writer.write_all(&0.0f32.to_le_bytes()).unwrap();
        }
        let body = total_frames - pad * 2;
        for i in 0..body {
            let v = if (i % 480) < 240 { 0.25f32 } else { -0.25f32 };
            writer.write_all(&v.to_le_bytes()).unwrap();
            writer.write_all(&v.to_le_bytes()).unwrap();
        }
        for _ in 0..pad {
            writer.write_all(&0.0f32.to_le_bytes()).unwrap();
            writer.write_all(&0.0f32.to_le_bytes()).unwrap();
        }
        writer.flush().unwrap();
    }
    let (item_big, _) = add_audio(
        &tight.lib,
        &std::fs::read(&path_big).unwrap(),
        "wav",
        "長尺 WAV",
    );
    let big_job = tight.run(tight_rec.id, &[item_big], BatchMode::Overwrite);
    assert_done(&big_job);
    let big_rows: Vec<(String, Option<String>, Option<String>)> = tight
        .lib
        .db()
        .read(|c| {
            let mut stmt =
                c.prepare("SELECT state, code, message FROM batch_items WHERE job_id = ?1")?;
            Ok(stmt
                .query_map([big_job.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .unwrap();
    assert_eq!(
        outcomes(&tight, big_job.id)[&item_big],
        ("適用する".into(), None),
        "big_rows={big_rows:?}"
    );

    assert_consistent(&env.lib);
    assert_consistent(&tight.lib);
}

/// M32a tri-review #1・#2：
/// - 予算不足（Batch 推論要求 > 予算全体）がハングせずエラーで失敗すること
/// - Batch ML 待機/実行中に Editor の Interactive ML が並行実行されてデッドロックしないこと
#[test]
fn ml_batch_budget_overflow_fails_promptly_and_no_deadlock_with_editor() {
    use super::starter_recipes;

    // 1. 極小予算（1024 B）ではハングせず失敗で抜けること
    let (provider, _) = FakeBatchMlProvider::fixed_box();
    let tiny = BatchEnv::with_ml(Arc::new(provider), Hooks::default(), Some(1024));
    let (item, _) = tiny.png(301);
    let rt = tiny.engine.runtime().unwrap().clone();
    let rec =
        starter_recipes::import_starter(tiny.lib.db(), &rt, "subject-cutout-trim-png").unwrap();
    let job = tiny.run(rec.id, &[item], BatchMode::Overwrite);
    assert_done(&job);
    assert_eq!(
        env_row_state(&tiny, job.id, item),
        "failed",
        "予算超過はハングせず failed になること"
    );

    // 2. Batch が Arbiter を保持していないタイミングで Editor が Interactive 優先で完了し、
    //    予算圧迫下でも AB-BA デッドロックしないこと（Batch の generate_mask が Arbiter 解放を同期確認）
    let (batch_provider, _calls) = FakeBatchMlProvider::fixed_box();
    let env = BatchEnv::with_ml(Arc::new(batch_provider), Hooks::default(), Some(4 << 20));
    let (img_a, _) = env.png(302);
    let (img_b, _) = env.png(303);
    let rt_env = env.engine.runtime().unwrap().clone();
    let rec_env =
        starter_recipes::import_starter(env.lib.db(), &rt_env, "subject-cutout-trim-png").unwrap();
    let arbiter = env.engine.ml_arbiter();
    let held_bulk = arbiter
        .acquire(super::services::MlPriority::Bulk, &NoMonitor)
        .unwrap();
    let budget_clone = rt_env.budget().clone();
    let rec_id = rec_env.id;
    let jobs_clone = env.jobs.clone();
    let lib_clone = env.lib.clone();
    let engine_clone = env.engine.clone();
    let batch_thread = std::thread::spawn(move || {
        start_batch(
            lib_clone.db(),
            &jobs_clone,
            &engine_clone,
            &BatchRequest {
                source: RecipeSource::Recipe(rec_id),
                items: vec![img_a, img_b],
                mode: BatchMode::Overwrite,
                include_drafts: false,
            },
        )
        .unwrap()
    });
    std::thread::sleep(Duration::from_millis(80));
    // Batch が Arbiter 待機中に MemoryBudget を一切確保していないことを検証（全量 4 MiB を即確保可能）
    let whole_budget = budget_clone
        .try_acquire(4 << 20, kura_engine::budget::Class::Interactive)
        .expect("Batch は Arbiter 待機中に MemoryBudget を保持していないこと");
    drop(whole_budget);
    drop(held_bulk);
    let jid = batch_thread.join().unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    let j = env.jobs.get(jid).unwrap();
    assert_done(&j);
    assert_consistent(&env.lib);
}

fn env_row_state(env: &BatchEnv, job_id: i64, item_id: i64) -> String {
    env.rows(job_id)
        .into_iter()
        .find(|r| r.0 == item_id)
        .map(|r| r.1)
        .unwrap()
}

/// M32a tri-review #3：`commit_group` の barrier 失敗・クラッシュ再開（`decoding = 1` ＋ 残骸 `edit_job_blobs`）でも
/// 行スコープピン（`row_ord >= 0`）が漏れなく解放され、単発保存 `-1` ピンと `edit_ml_assets` キャッシュが残ること。
#[test]
fn ml_batch_barrier_failure_and_crash_resume_release_pins_without_leaks() {
    use super::starter_recipes;

    let (provider, _) = FakeBatchMlProvider::fixed_box();
    let env = BatchEnv::with_ml(Arc::new(provider), Hooks::default(), None);
    let (item_a, _) = env.png(311);
    let (item_b, _) = env.png(312);
    let rt = env.engine.runtime().unwrap().clone();
    let rec =
        starter_recipes::import_starter(env.lib.db(), &rt, "subject-cutout-trim-png").unwrap();

    // 1. 本番 commit_group で barrier 失敗を起こす → GroupPins::drop で残全行の edit_job_blobs が解放される
    env.durability.fail_barrier.store(true, Ordering::SeqCst);
    let failed_job = env.run(rec.id, &[item_a, item_b], BatchMode::Overwrite);
    env.durability.fail_barrier.store(false, Ordering::SeqCst);
    assert_eq!(failed_job.state, JobState::Failed);
    assert_eq!(
        count(
            &env.lib,
            "SELECT count(*) FROM edit_job_blobs WHERE row_ord >= 0"
        ),
        0,
        "barrier 失敗後に row_ord >= 0 のピンが残っていないこと"
    );
    assert!(
        count(&env.lib, "SELECT count(*) FROM edit_ml_assets") >= 1,
        "キャッシュは保持されること"
    );

    // 2. クラッシュ後の再開（decoding = 1 ＋ 残骸 row_ord >= 0）で清掃＆Crashed 化され、正常行は完了すること
    let stopped = BatchEnv::build_with_runtime(
        None,
        None,
        false,
        Hooks::default(),
        None,
        Some(1),
        Some(Arc::new(FakeBatchMlProvider::fixed_box().0)),
    );
    let (s_a, _) = stopped.png(313);
    let (s_b, _) = stopped.png(314);
    let s_rt = stopped.engine.runtime().unwrap().clone();
    let s_rec = starter_recipes::import_starter(stopped.lib.db(), &s_rt, "subject-cutout-trim-png")
        .unwrap();
    let crash_job_id = start_batch(
        stopped.lib.db(),
        &stopped.jobs,
        &stopped.engine,
        &BatchRequest {
            source: RecipeSource::Recipe(s_rec.id),
            items: vec![s_a, s_b],
            mode: BatchMode::Overwrite,
            include_drafts: false,
        },
    )
    .unwrap();
    let (orig_blob,): (i64,) = stopped
        .lib
        .db()
        .read(|c| {
            c.query_row("SELECT id FROM blobs LIMIT 1", [], |r| Ok((r.get(0)?,)))
                .map_err(Into::into)
        })
        .unwrap();
    stopped
        .lib
        .db()
        .write(move |tx| {
            tx.execute(
                "UPDATE batch_items SET decoding = 1 WHERE job_id = ?1 AND ord = 0",
                [crash_job_id],
            )?;
            tx.execute(
                "INSERT INTO edit_job_blobs (job_id, row_ord, blob_id) VALUES (?1, 0, ?2)",
                params![crash_job_id, orig_blob],
            )?;
            Ok(())
        })
        .unwrap();
    let _ = stopped.jobs.start();
    assert!(stopped.jobs.wait_idle(WAIT));
    let resumed = stopped.jobs.get(crash_job_id).unwrap();
    assert_done(&resumed);
    assert_eq!(env_row_state(&stopped, crash_job_id, s_a), "failed");
    assert_eq!(env_row_state(&stopped, crash_job_id, s_b), "saved");
    assert_eq!(
        count(
            &stopped.lib,
            "SELECT count(*) FROM edit_job_blobs WHERE row_ord >= 0"
        ),
        0,
        "再開後にクラッシュ残骸 edit_job_blobs が清掃されていること"
    );
    assert_consistent(&env.lib);
    assert_consistent(&stopped.lib);
}

/// M32a tri-review #4：
/// - Batch ML 適用後（トリムなし）のアイテムを Editor で開くと `ml_mask_stale == false` であること
/// - 破損したキャッシュ PNG は `lookup_cached_verified` で無効化され再推論に回ること
#[test]
fn ml_batch_matches_editor_input_key_and_invalidates_corrupt_cache() {
    let (provider, calls) = FakeBatchMlProvider::fixed_box();
    let env = BatchEnv::with_ml(Arc::new(provider), Hooks::default(), None);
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

    // トリムなしの ML 背景切り抜きレシピ（image.blank + layer.blend → mask.refine + mask.erase）
    let mut g = Graph::new_single();
    let slot_digest = kura_engine::recipe::ml_slot_digest("subject_mask");
    g.inputs.push(kura_engine::doc::InputSlot {
        id: InputId(1),
        role: kura_engine::doc::InputRole::Fixed { hash: slot_digest },
        decode: DecodeOptions::default(),
    });
    g.nodes.push(kura_engine::doc::Node {
        id: NodeId(1),
        op: "mask.erase".into(),
        v: 1,
        params: json!({ "opacity": 1.0 }),
        inputs: vec![
            kura_engine::doc::PortRef::Input { id: InputId(0) },
            kura_engine::doc::PortRef::Input { id: InputId(1) },
        ],
        seed: 0,
        enabled: true,
        meta: None,
    });
    g.next_id = 2;
    g.outputs[0].from = kura_engine::doc::PortRef::Node { id: NodeId(1) };
    let recipe = kura_engine::recipe::Recipe {
        name: "ML 消し".into(),
        description: String::new(),
        kind: kura_engine::recipe::RecipeKind::Each,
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

    // Editor で開いて ml_mask_stale == Some(false) を確認（Batch と Editor の input_key 一致）
    let eenv = super::editor::EditorEnv {
        library: &env.lib,
        jobs: &env.jobs,
        engine: &env.engine,
    };
    let opened = super::editor::open(
        &eenv,
        &super::editor::OpenRequest {
            item_id: item_a,
            viewport: super::editor::Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    if let super::editor::ViewOutcome::Shown(super::editor::ViewInfo::Image(iv)) =
        opened.outcome.view
    {
        let ml_layer = iv
            .layers
            .as_ref()
            .and_then(|t| t.layers.iter().find(|l| l.ml_mask_generator.is_some()));
        assert!(
            ml_layer.is_some(),
            "ML マスク由来レイヤーが認識されること: {:?}",
            iv.layers
        );
        assert!(
            !ml_layer.unwrap().ml_mask_stale,
            "Batch の input_key が Editor と一致し ml_mask_stale が false であること"
        );
    }
    super::editor::close(&env.engine, &opened.session);

    // キャッシュ PNG 実ファイルを破損させ、同画素 item_b へ実行 → 無効化されて再推論される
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
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "破損キャッシュ PNG は無効化され再推論が走ること"
    );
    let state_b = env_row_state(&env, job2.id, item_b);
    assert!(
        matches!(state_b.as_str(), "saved" | "existing"),
        "同一ハッシュ再推論でも破損 CAS が自己修復され item_b が saved/existing になること: {state_b}"
    );
    let repaired_bytes = std::fs::read(&mask_path).unwrap();
    assert_eq!(
        *blake3::hash(&repaired_bytes).as_bytes(),
        h,
        "同一ハッシュの破損 CAS ファイルが正常バイトで原子的置換されること"
    );
    assert!(
        CodecSet::pinned()
            .shape_path(
                &mask_path,
                "png",
                &DecodeOptions::default(),
                &kura_engine::Limits::default(),
            )
            .is_ok_and(|(s, _)| matches!(
                s,
                Shape::Image {
                    fmt: PixelFormat::Gray8,
                    ..
                }
            )),
        "修復後の CAS ファイルが有効な Gray8 PNG であること"
    );
    assert_consistent(&env.lib);

    // C2: expected_dims == None の lookup_cached も未参照の破損ファイルを検出・完全回収し
    // unreferenced == 0 と整合性（assert_consistent）を保つこと
    let fresh_mask = {
        let px = kura_engine::value::Raster::from_rows(
            2,
            2,
            PixelFormat::Gray8,
            None,
            &[10, 200, 200, 10],
        )
        .unwrap();
        let val = Value::Image(Arc::new(kura_engine::value::Image {
            px,
            meta: kura_engine::value::ImageMeta::default(),
        }));
        CodecSet::pinned()
            .encode_bytes(&val, "png", &json!({}), &NoMonitor)
            .unwrap()
            .0
    };
    let orphan_hit = super::ml_assets::register_png(
        &env.lib,
        &fresh_mask,
        &super::ml_assets::NewMlAsset {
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
    let hit_none = super::ml_assets::lookup_cached(
        &env.lib,
        &[0x77; 32],
        "vision.foreground/1",
        "{}",
        &[0x99; 32],
    )
    .unwrap();
    assert!(
        hit_none.is_none(),
        "expected_dims == None でも破損 PNG を検出すること"
    );
    assert!(
        !orphan_path.exists(),
        "未参照の破損キャッシュファイルが完全に回収されること"
    );
    assert_eq!(
        env.lib
            .db()
            .read(crate::library::ledger::unreferenced)
            .unwrap(),
        0
    );
    assert_consistent(&env.lib);
}

/// M32a re-review C1：
/// `MemoryBudget = 64 MiB` で Editor を開いた状態（`reserved = 32 MiB`）で、
/// `need > 32 MiB` の Batch ML を起動しつつ開いている Editor から `ml_remove_background` を実行しても
/// デッドロックせず Editor 側が完了し、Editor クローズ後に Batch 側も `saved` で完了すること。
#[test]
fn ml_batch_open_editor_reserved_budget_no_deadlock() {
    let (provider, _) = FakeBatchMlProvider::fixed_box();
    // 予算 70 MiB（Editor 開放時は reserved = 35 MiB）。
    // 2048×2048 RGBA8（16 MiB）は ML 確保量 9*4M = 36 MiB（> 35 MiB reserved）かつ
    // トリムなし mask.erase の保存ピークが 70 MiB 以下に収まる。
    let env = BatchEnv::with_ml(Arc::new(provider), Hooks::default(), Some(70 << 20));
    let rt = env.engine.runtime().unwrap().clone();
    let mut g = Graph::new_single();
    let slot_digest = kura_engine::recipe::ml_slot_digest("subject_mask");
    g.inputs.push(kura_engine::doc::InputSlot {
        id: InputId(1),
        role: kura_engine::doc::InputRole::Fixed { hash: slot_digest },
        decode: DecodeOptions::default(),
    });
    g.nodes.push(kura_engine::doc::Node {
        id: NodeId(1),
        op: "mask.erase".into(),
        v: 1,
        params: json!({ "opacity": 1.0 }),
        inputs: vec![
            kura_engine::doc::PortRef::Input { id: InputId(0) },
            kura_engine::doc::PortRef::Input { id: InputId(1) },
        ],
        seed: 0,
        enabled: true,
        meta: None,
    });
    // ML 後段で小さく切り出し、PNG 書き出し作業領域が予算 70 MiB を超えないようにする
    g.nodes.push(kura_engine::doc::Node {
        id: NodeId(2),
        op: "image.crop".into(),
        v: 1,
        params: json!({ "rect": { "x": 0, "y": 0, "w": 64, "h": 64 } }),
        inputs: vec![kura_engine::doc::PortRef::Node { id: NodeId(1) }],
        seed: 0,
        enabled: true,
        meta: None,
    });
    g.next_id = 3;
    g.outputs[0].from = kura_engine::doc::PortRef::Node { id: NodeId(2) };
    let recipe = kura_engine::recipe::Recipe {
        name: "ML 消し（予算）".into(),
        description: String::new(),
        kind: kura_engine::recipe::RecipeKind::Each,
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

    // Editor 用小さい画像（64×64）
    let (ed_item, _) = env.png(401);
    // Batch 用大きい単色画像（2048×2048 RGBA8: 1 枚 16 MiB → ML 確保量 >= 36 MiB > reserved 35 MiB）
    let big_png = {
        let px = kura_engine::value::Raster::from_rows(
            2048,
            2048,
            PixelFormat::Rgba8,
            None,
            &vec![200u8; 2048 * 2048 * 4],
        )
        .unwrap();
        let val = Value::Image(Arc::new(kura_engine::value::Image {
            px,
            meta: kura_engine::value::ImageMeta::default(),
        }));
        CodecSet::pinned()
            .encode_bytes(&val, "png", &json!({}), &NoMonitor)
            .unwrap()
            .0
    };
    let (big_item, _) = add_item(&env.lib, &big_png, "png", "大きい画像");

    let eenv = super::editor::EditorEnv {
        library: &env.lib,
        jobs: &env.jobs,
        engine: &env.engine,
    };
    let opened = super::editor::open(
        &eenv,
        &super::editor::OpenRequest {
            item_id: ed_item,
            viewport: super::editor::Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    // Editor が開いているので reserved = 35 MiB
    assert_eq!(rt.budget().usage().unwrap().reserved, 35 << 20);

    // Batch ML（need > 35 MiB）を起動：try_acquire 失敗で ml_slot を手放して budget 待機に入る
    let jid = env.start(rec_id, &[big_item], BatchMode::Overwrite, false);
    std::thread::sleep(Duration::from_millis(120));

    // Editor から ml_remove_background を実行 → デッドロックせず即完了すること
    let ed_out = super::editor::ml_remove_background(
        &eenv,
        &opened.session,
        super::editor::MlRemoveBgTarget::Background,
        &super::editor::Viewport::whole(),
    )
    .unwrap();
    assert!(
        matches!(ed_out, super::editor::MlStepOutcome::Applied { .. }),
        "Editor ML がデッドロックせず完了すること: {ed_out:?}"
    );

    // Editor を閉じると Batch が再確保して完了すること
    super::editor::close(&env.engine, &opened.session);
    assert!(env.jobs.wait_idle(Duration::from_secs(30)));
    let j = env.jobs.get(jid).unwrap();
    assert_done(&j);
    let err_msgs: Vec<(i64, String, Option<String>, Option<String>)> = env
        .lib
        .db()
        .read(|c| {
            let mut st = c.prepare(
                "SELECT item_id, state, code, message FROM batch_items WHERE job_id = ?1",
            )?;
            let rows = st.query_map([jid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap();
    assert_eq!(
        env_row_state(&env, jid, big_item),
        "saved",
        "rows: {err_msgs:?}"
    );
    assert_consistent(&env.lib);
}

/// M32a tri-review #10：
/// - 既存 Gray8 Fixed マスクを持つ編集済み RGBA 画像への ML レシピ precheck が NotApplicable にならず通る
/// - 64MP 超画像は NotApplicable として拒否される
/// - 上書き＋AudioTrimSilence＋loop_range 設定済み音声で Loss::Settings が警告される
/// - AudioTrimSilence＋NoLength（MP3＋終わりからの秒）で両方の note が保持される
#[test]
fn ml_batch_precheck_existing_fixed_mask_over_64mp_and_audio_notes() {
    use super::starter_recipes;

    let env = BatchEnv::new();
    let rt = env.engine.runtime().unwrap().clone();
    let ml_rec =
        starter_recipes::import_starter(env.lib.db(), &rt, "subject-cutout-trim-png").unwrap();

    // 1. 既存 Gray8 Fixed マスクを持つ編集済み RGBA 画像
    let (edited, _) = env.png(331);
    let (ew, eh): (u32, u32) = env
        .lib
        .db()
        .read(|c| {
            c.query_row(
                "SELECT width, height FROM items WHERE id = ?1",
                [edited],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(Into::into)
        })
        .unwrap();
    let gray_png = {
        let px = kura_engine::value::Raster::from_rows(
            ew,
            eh,
            PixelFormat::Gray8,
            None,
            &vec![255u8; (ew * eh) as usize],
        )
        .unwrap();
        let val = Value::Image(Arc::new(kura_engine::value::Image {
            px,
            meta: kura_engine::value::ImageMeta::default(),
        }));
        CodecSet::pinned()
            .encode_bytes(&val, "png", &json!({}), &NoMonitor)
            .unwrap()
            .0
    };
    let mask_hash = blake3::hash(&gray_png);
    let mask_path = env.lib.layout().content_path(mask_hash.as_bytes(), "png");
    if let Some(parent) = mask_path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&mask_path, &gray_png).unwrap();
    let mask_bytes = *mask_hash.as_bytes();
    let gray_len = gray_png.len() as u64;
    let (mask_blob_id, _) = env
        .lib
        .db()
        .write(move |tx| {
            let id = crate::library::ledger::register(tx, &mask_bytes, "png", gray_len, 0)?;
            Ok((id, ()))
        })
        .unwrap();
    let mut head_g = Graph::new_single();
    head_g.inputs.push(kura_engine::doc::InputSlot {
        id: InputId(1),
        role: kura_engine::doc::InputRole::Fixed {
            hash: Digest(*mask_hash.as_bytes()),
        },
        decode: DecodeOptions::default(),
    });
    head_g.nodes.push(kura_engine::doc::Node {
        id: NodeId(1),
        op: "mask.erase".into(),
        v: 1,
        params: json!({ "opacity": 1.0 }),
        inputs: vec![
            kura_engine::doc::PortRef::Input { id: InputId(0) },
            kura_engine::doc::PortRef::Input { id: InputId(1) },
        ],
        seed: 0,
        enabled: true,
        meta: None,
    });
    head_g.next_id = 2;
    head_g.outputs[0].from = kura_engine::doc::PortRef::Node { id: NodeId(1) };
    // ヘッドバージョンとして直接保存（簡易登録）
    env.lib
        .db()
        .write(move |tx| {
            let parts = kura_engine::doc_parts::split(&head_g).unwrap();
            let now = crate::time::now_ms();
            let doc_id = super::store::put_doc(tx, &parts, now)?;
            let rec_json = serde_json::json!({ "v": 1, "engine": kura_engine::VERSION }).to_string();
            tx.execute(
                "INSERT INTO item_versions (item_id, version, kind, doc_id, base_version, revert_to, output_hash, ext, size_bytes, record, file_blob_id, file_state, replaced_at, created_at)
                 SELECT i.id, 0, 'original', NULL, NULL, NULL, b.hash, b.ext, i.size_bytes, ?3, i.blob_id, 'kept', ?2, ?2
                   FROM items i JOIN blobs b ON b.id = i.blob_id WHERE i.id = ?1",
                params![edited, now, rec_json],
            )?;
            tx.execute(
                "INSERT INTO item_versions (item_id, version, kind, doc_id, base_version, revert_to, output_hash, ext, size_bytes, record, file_blob_id, file_state, replaced_at, created_at)
                 SELECT i.id, 1, 'edit', ?2, 0, NULL, b.hash, b.ext, i.size_bytes, ?4, i.blob_id, 'hold', NULL, ?3
                   FROM items i JOIN blobs b ON b.id = i.blob_id WHERE i.id = ?1",
                params![edited, doc_id, now, rec_json],
            )?;
            tx.execute(
                "INSERT INTO item_version_inputs (version_id, input, role, source_hash, value_digest, recorded, anchor_id)
                 SELECT id, 1, 'fixed', ?2, ?2, '{}', NULL FROM item_versions WHERE item_id = ?1 AND version = 1",
                params![edited, mask_bytes.as_slice()],
            )?;
            let _ = mask_blob_id;
            Ok(())
        })
        .unwrap();
    let p_fixed = precheck_of(
        &env,
        RecipeSource::Recipe(ml_rec.id),
        &[edited],
        BatchMode::Overwrite,
        false,
    );
    assert_eq!(
        p_fixed.apply,
        vec![edited],
        "既存 Gray8 Fixed マスクを持つ編集済み画像が NotApplicable にならないこと: {p_fixed:#?}"
    );

    // 2. 64MP 超（10_000 × 7_000 = 70MP）PNG ヘッダは NotApplicable
    let huge_png = {
        let crc32 = |data: &[u8]| -> u32 {
            let mut crc = 0xffff_ffffu32;
            for &b in data {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    crc = if crc & 1 != 0 {
                        (crc >> 1) ^ 0xedb8_8320
                    } else {
                        crc >> 1
                    };
                }
            }
            !crc
        };
        let mut out = Vec::new();
        out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        let mut ihdr = Vec::from(&b"IHDR"[..]);
        ihdr.extend_from_slice(&10_000u32.to_be_bytes());
        ihdr.extend_from_slice(&7_000u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
        out.extend_from_slice(&13u32.to_be_bytes());
        out.extend_from_slice(&ihdr);
        out.extend_from_slice(&crc32(&ihdr).to_be_bytes());
        let idat_data = b"\x78\x9c\x03\x00\x00\x00\x00\x01";
        let mut idat = Vec::from(&b"IDAT"[..]);
        idat.extend_from_slice(idat_data);
        out.extend_from_slice(&(idat_data.len() as u32).to_be_bytes());
        out.extend_from_slice(&idat);
        out.extend_from_slice(&crc32(&idat).to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(b"IEND");
        out.extend_from_slice(&0xae42_6082u32.to_be_bytes());
        out
    };
    let (huge_item, _) = add_item(&env.lib, &huge_png, "png", "巨大画像");
    let p_huge = precheck_of(
        &env,
        RecipeSource::Recipe(ml_rec.id),
        &[huge_item],
        BatchMode::Overwrite,
        false,
    );
    assert_eq!(
        predicted(&p_huge)[&huge_item],
        ("skipped".into(), Some("NotApplicable".into())),
        "p_huge={p_huge:#?}"
    );
    // M2: 実バッチ実行でも 64MP 超画像はデコードせずに NotApplicable でスキップすること
    let huge_job = env.run(ml_rec.id, &[huge_item], BatchMode::Overwrite);
    assert_done(&huge_job);
    assert_eq!(
        outcomes(&env, huge_job.id)[&huge_item],
        ("skipped".into(), Some("NotApplicable".into()))
    );

    // H1: binding なし ML レシピでも前段 image.crop がバッチ実行時に拒否されること
    let mut bad_crop_g = Graph::new_single();
    let slot_d = kura_engine::recipe::ml_slot_digest("subject_mask");
    bad_crop_g.inputs.push(kura_engine::doc::InputSlot {
        id: InputId(1),
        role: kura_engine::doc::InputRole::Fixed { hash: slot_d },
        decode: DecodeOptions::default(),
    });
    bad_crop_g.nodes.push(kura_engine::doc::Node {
        id: NodeId(1),
        op: "image.crop".into(),
        v: 1,
        params: json!({ "rect": { "x": 100, "y": 100, "w": 64, "h": 64 } }),
        inputs: vec![kura_engine::doc::PortRef::Input { id: InputId(0) }],
        seed: 0,
        enabled: true,
        meta: None,
    });
    bad_crop_g.nodes.push(kura_engine::doc::Node {
        id: NodeId(2),
        op: "mask.erase".into(),
        v: 1,
        params: json!({ "opacity": 1.0 }),
        inputs: vec![
            kura_engine::doc::PortRef::Node { id: NodeId(1) },
            kura_engine::doc::PortRef::Input { id: InputId(1) },
        ],
        seed: 0,
        enabled: true,
        meta: None,
    });
    bad_crop_g.next_id = 3;
    bad_crop_g.outputs[0].from = kura_engine::doc::PortRef::Node { id: NodeId(2) };
    let bad_crop_r = kura_engine::recipe::Recipe {
        name: "crop前段".into(),
        description: String::new(),
        kind: kura_engine::recipe::RecipeKind::Each,
        graph: bad_crop_g,
        bindings: Vec::new(),
        ml_inputs: vec![kura_engine::recipe::MlInputSlot {
            slot: "subject_mask".into(),
            generator: "vision.foreground/1".into(),
            params_json: json!({}),
            decode: DecodeOptions::default(),
        }],
        pre_steps: Vec::new(),
    };
    let bad_crop_id = env
        .lib
        .db()
        .write(move |tx| recipes::insert(tx, &bad_crop_r, 3))
        .unwrap();
    let bad_res = super::batch::start_batch(
        env.lib.db(),
        &env.jobs,
        &env.engine,
        &BatchRequest {
            source: RecipeSource::Recipe(bad_crop_id),
            items: vec![edited],
            mode: BatchMode::Overwrite,
            include_drafts: false,
        },
    );
    assert!(
        bad_res.is_err(),
        "crop 前段 ML レシピは投入前に拒否されること"
    );

    // 3. 上書き＋AudioTrimSilence＋loop_range → Loss::Settings
    let audio_rec =
        starter_recipes::import_starter(env.lib.db(), &rt, "audio-trim-lufs14-ogg").unwrap();
    let wav = noise_file(&CodecSet::pinned(), "wav", 2, 4_000, 332);
    let (loop_audio, _) = add_audio(&env.lib, &wav, "wav", "ループ付き");
    env.lib
        .db()
        .write(move |tx| {
            crate::asset::set_settings(
                tx,
                &[loop_audio],
                &crate::asset::SettingsPatch {
                    loop_range: Some(crate::asset::Change::Set((100, 1000))),
                    ..Default::default()
                },
                crate::time::now_ms(),
            )?;
            Ok(())
        })
        .unwrap();
    let p_loop = precheck_of(
        &env,
        RecipeSource::Recipe(audio_rec.id),
        &[loop_audio],
        BatchMode::Overwrite,
        false,
    );
    assert!(
        p_loop.losses.iter().any(|l| l.loss == Loss::Settings),
        "上書き＋AudioTrimSilence＋loop_range で Loss::Settings が出ること: {p_loop:#?}"
    );

    // 4. AudioTrimSilence ＋ NoLength（MP3 ＋ 終わりからの秒）で両方の note が保持されること
    let (mp3_item, _) = add_audio(&env.lib, &fixture("mp3-lame.mp3"), "mp3", "MP3");
    let mut mp3_g = Graph::new_single();
    mp3_g
        .push_linear("audio.trim", 1, json!({ "start": 0, "end": 1000 }), 0)
        .unwrap();
    mp3_g.outputs[0].format = FormatChoice::To {
        format: "ogg".into(),
        options: json!({}),
    };
    let mp3_recipe = kura_engine::recipe::Recipe {
        name: "無音トリム＋終わりから".into(),
        description: String::new(),
        kind: kura_engine::recipe::RecipeKind::Each,
        graph: mp3_g,
        bindings: vec![Binding {
            node: NodeId(1),
            param: "end".into(),
            part: None,
            from: Source::Time {
                ms: 250,
                anchor: TimeAnchor::End,
            },
        }],
        ml_inputs: Vec::new(),
        pre_steps: vec![kura_engine::recipe::PreAnalysisStep::AudioTrimSilence {
            threshold_db: -60.0,
            min_silence_ms: 100,
            pad_ms: 10,
        }],
    };
    let mp3_rec_id = env
        .lib
        .db()
        .write(move |tx| recipes::insert(tx, &mp3_recipe, 2))
        .unwrap();
    let p_mp3 = precheck_of(
        &env,
        RecipeSource::Recipe(mp3_rec_id),
        &[mp3_item],
        BatchMode::Overwrite,
        false,
    );
    let codes: Vec<&str> = p_mp3.unchecked.iter().map(|g| g.code.as_str()).collect();
    assert!(
        codes.contains(&"AudioTrimSilence") && codes.contains(&"NoLength"),
        "両方の note が保持されること: {codes:?}"
    );
}

/// 独立再レビュー最終修正 Medium 回帰テスト：
/// 既存 `Fixed` 入力（`InputId(1)`）を持つ編集済み `head_doc`（`version = 1`）に対し、
/// `ml_inputs` と非空 `bindings`（`SettingKey::Grid`）の両方を持つレシピが
/// `precheck` で `apply` に入り、実バッチ実行でも `InputId(1)` 欠落でスキップされず `saved` になること。
#[test]
fn ml_batch_with_bindings_on_edited_head_with_fixed_input_saves() {
    let (provider, calls) = FakeBatchMlProvider::fixed_box();
    let env = BatchEnv::with_ml(Arc::new(provider), Hooks::default(), None);

    // 16×16 RGBA8 画像と既存 Gray8 Fixed マスク
    let png = {
        let px = kura_engine::value::Raster::from_rows(
            16,
            16,
            PixelFormat::Rgba8,
            None,
            &vec![200u8; 16 * 16 * 4],
        )
        .unwrap();
        let val = Value::Image(Arc::new(kura_engine::value::Image {
            px,
            meta: kura_engine::value::ImageMeta::default(),
        }));
        CodecSet::pinned()
            .encode_bytes(&val, "png", &json!({}), &NoMonitor)
            .unwrap()
            .0
    };
    let (edited, _) = add_item(&env.lib, &png, "png", "編集済み画像");
    // Editor 経由で本物の ML 背景削除版（version = 1, InputId(1) = Fixed マスク）を保存する
    let eenv = super::editor::EditorEnv {
        library: &env.lib,
        jobs: &env.jobs,
        engine: &env.engine,
    };
    let opened = super::editor::open(
        &eenv,
        &super::editor::OpenRequest {
            item_id: edited,
            viewport: super::editor::Viewport::whole(),
            from_draft: false,
            flatten_layers: false,
        },
    )
    .unwrap();
    let ed_out = super::editor::ml_remove_background(
        &eenv,
        &opened.session,
        super::editor::MlRemoveBgTarget::Background,
        &super::editor::Viewport::whole(),
    )
    .unwrap();
    assert!(matches!(
        ed_out,
        super::editor::MlStepOutcome::Applied { .. }
    ));
    let save_started = super::editor::save(
        &eenv,
        &opened.session,
        super::editor::SaveMode::Overwrite,
        None,
    )
    .unwrap();
    assert!(env.jobs.wait_idle(WAIT));
    assert_done(&env.jobs.get(save_started.job).unwrap());
    super::editor::close(eenv.engine, &opened.session);
    assert!(head(&env.lib, edited).version >= 1);

    env.lib
        .db()
        .write(move |tx| {
            let now = crate::time::now_ms();
            crate::asset::set_settings(
                tx,
                &[edited],
                &crate::asset::SettingsPatch {
                    grid: Some(crate::asset::Change::Set(crate::asset::GridSetting {
                        cell_w: 8,
                        cell_h: 8,
                        offset_x: 0,
                        offset_y: 0,
                        gap_x: 0,
                        gap_y: 0,
                        count: None,
                    })),
                    ..Default::default()
                },
                now,
            )?;
            Ok(())
        })
        .unwrap();

    // ml_inputs（subject_mask）＋ 非空 bindings（SettingKey::Grid）のレシピ
    let mut g = Graph::new_single();
    let slot_digest = kura_engine::recipe::ml_slot_digest("subject_mask");
    g.inputs.push(kura_engine::doc::InputSlot {
        id: InputId(1),
        role: kura_engine::doc::InputRole::Fixed { hash: slot_digest },
        decode: DecodeOptions::default(),
    });
    g.nodes.push(kura_engine::doc::Node {
        id: NodeId(1),
        op: "mask.erase".into(),
        v: 1,
        params: json!({ "opacity": 1.0 }),
        inputs: vec![
            kura_engine::doc::PortRef::Input { id: InputId(0) },
            kura_engine::doc::PortRef::Input { id: InputId(1) },
        ],
        seed: 0,
        enabled: true,
        meta: None,
    });
    g.nodes.push(kura_engine::doc::Node {
        id: NodeId(2),
        op: "sprite.split_grid".into(),
        v: 1,
        params: json!({
            "grid": { "cellW": 8, "cellH": 8, "offsetX": 0, "offsetY": 0, "gapX": 0, "gapY": 0 },
            "durationMs": 100,
            "skipEmpty": false
        }),
        inputs: vec![kura_engine::doc::PortRef::Node { id: NodeId(1) }],
        seed: 0,
        enabled: true,
        meta: None,
    });
    g.nodes.push(kura_engine::doc::Node {
        id: NodeId(3),
        op: "sprite.pack_grid".into(),
        v: 1,
        params: json!({ "columns": 1, "gapX": 0, "gapY": 0, "fill": null }),
        inputs: vec![kura_engine::doc::PortRef::Node { id: NodeId(2) }],
        seed: 0,
        enabled: true,
        meta: None,
    });
    g.next_id = 4;
    g.outputs[0].from = kura_engine::doc::PortRef::Node { id: NodeId(3) };
    let recipe = kura_engine::recipe::Recipe {
        name: "ML＋グリッド".into(),
        description: String::new(),
        kind: kura_engine::recipe::RecipeKind::Each,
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
    assert_eq!(
        p.apply,
        vec![edited],
        "precheck で apply に入ること: {p:#?}"
    );

    let job = env.run(rec_id, &[edited], BatchMode::Overwrite);
    assert_done(&job);
    assert_eq!(env_row_state(&env, job.id, edited), "saved");
    assert!(calls.load(Ordering::SeqCst) >= 1);
    assert_consistent(&env.lib);
}

struct BatchModelsFactory {
    inner: FakeEngineFactory,
    mgr: Arc<crate::ml_models::MlModelManager>,
    budget: Option<u64>,
}
impl EngineFactory for BatchModelsFactory {
    fn runtime_config(&self) -> crate::edit::RuntimeConfig {
        let mut cfg = self.inner.runtime_config();
        if let Some(b) = self.budget {
            cfg.budget = Some(b);
        }
        cfg
    }
    fn codecs(&self, work_dir: &std::path::Path) -> CodecSet {
        self.inner.codecs(work_dir)
    }
    fn ml_mask_provider(&self) -> Option<Arc<dyn crate::ml_worker::MlMaskProvider>> {
        self.inner.ml_mask_provider()
    }
    fn ml_model_manager(&self) -> Option<Arc<crate::ml_models::MlModelManager>> {
        Some(self.mgr.clone())
    }
}

fn make_ready_birefnet_mgr(root: &std::path::Path) -> Arc<crate::ml_models::MlModelManager> {
    let mgr = Arc::new(crate::ml_models::MlModelManager::new(
        root.join("models"),
        Arc::new(crate::ml_models::NoopModelDownloader),
        Arc::new(crate::ml_models::NoopModelCompiler),
    ));
    mgr.install_fake_ready_for_test(crate::ml_models::MlModelId::BiRefNet);
    mgr
}

/// M32b-4: `coreml.birefnet/1` を含むレシピが一括実行でき、`saved` で完了する。
#[test]
fn ml_batch_birefnet_runs_and_saves_output() {
    let (provider, calls) = FakeBatchMlProvider::fixed_box();
    let dir = tempfile::tempdir().unwrap();
    let lib = Arc::new(Library::create(&dir.path().join("L")).unwrap());
    let mgr = make_ready_birefnet_mgr(dir.path());
    let factory: Arc<dyn EngineFactory> = Arc::new(BatchModelsFactory {
        inner: FakeEngineFactory::default().with_ml_provider(Arc::new(provider)),
        mgr,
        budget: None,
    });
    let engine = Arc::new(EngineServices::new(
        factory,
        lib.layout().staging_dir().join(ENGINE_WORK_DIR),
    ));
    let jobs = Arc::new(
        JobManager::new(
            lib.clone(),
            vec![(JobKind::Batch, Arc::new(BatchHandler::new(engine.clone())))],
            Arc::new(|_| {}),
        )
        .unwrap(),
    );
    let mut g = Graph::new_single();
    let slot_digest = kura_engine::recipe::ml_slot_digest("subject_mask");
    g.inputs.push(kura_engine::doc::InputSlot {
        id: InputId(1),
        role: kura_engine::doc::InputRole::Fixed { hash: slot_digest },
        decode: DecodeOptions::default(),
    });
    g.nodes.push(kura_engine::doc::Node {
        id: NodeId(1),
        op: "mask.erase".into(),
        v: 1,
        params: json!({ "opacity": 1.0 }),
        inputs: vec![
            kura_engine::doc::PortRef::Input { id: InputId(0) },
            kura_engine::doc::PortRef::Input { id: InputId(1) },
        ],
        seed: 0,
        enabled: true,
        meta: None,
    });
    g.next_id = 2;
    g.outputs[0].from = kura_engine::doc::PortRef::Node { id: NodeId(1) };
    let recipe = kura_engine::recipe::Recipe {
        name: "BiRefNet 切り抜き".into(),
        description: String::new(),
        kind: kura_engine::recipe::RecipeKind::Each,
        graph: g,
        bindings: Vec::new(),
        ml_inputs: vec![kura_engine::recipe::MlInputSlot {
            slot: "subject_mask".into(),
            generator: "coreml.birefnet/1".into(),
            params_json: json!({}),
            decode: DecodeOptions::default(),
        }],
        pre_steps: Vec::new(),
    };
    let rec_id = lib
        .db()
        .write(move |tx| recipes::insert(tx, &recipe, 1))
        .unwrap();
    let bytes = sprite(901);
    let (item, _) = add_item(&lib, &bytes, "png", "birefnet-901");

    let job = start_batch(
        lib.db(),
        &jobs,
        &engine,
        &BatchRequest {
            source: RecipeSource::Recipe(rec_id),
            items: vec![item],
            mode: BatchMode::Overwrite,
            include_drafts: false,
        },
    )
    .unwrap();
    jobs.start().unwrap();
    assert!(jobs.wait_idle(WAIT));
    let rows = rows_of(&lib, job);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, item);
    assert_eq!(rows[0].1, "saved");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "M32b-4 で BiRefNet は有効化済み"
    );
    assert_consistent(&lib);
}

/// M32b-3 M4 回帰：対話専用生成器（`coreml.sam2/1`・`coreml.lama/1`）を含むレシピは、
/// (1) `start_batch` で即時 `Invalid` 拒否され、
/// (2) 仮にジョブ入力 JSON に直接残存していても `BatchHandler` がデコード・ワーカー起動前に
///     早期 `Unsupported` でスキップすること（ワーカー呼出 0 回）。
#[test]
fn ml_batch_rejects_interactive_only_sam2_and_lama_early_without_invoking_worker() {
    for gen_id in ["coreml.sam2/1", "coreml.lama/1"] {
        let (provider, calls) = FakeBatchMlProvider::fixed_box();
        let env = BatchEnv::build_with_runtime(
            None,
            None,
            false,
            Hooks::default(),
            None,
            Some(1),
            Some(Arc::new(provider)),
        );
        let mut g = Graph::new_single();
        let slot_digest = kura_engine::recipe::ml_slot_digest("subject_mask");
        g.inputs.push(kura_engine::doc::InputSlot {
            id: InputId(1),
            role: kura_engine::doc::InputRole::Fixed { hash: slot_digest },
            decode: DecodeOptions::default(),
        });
        g.nodes.push(kura_engine::doc::Node {
            id: NodeId(1),
            op: "mask.erase".into(),
            v: 1,
            params: json!({ "opacity": 1.0 }),
            inputs: vec![
                kura_engine::doc::PortRef::Input { id: InputId(0) },
                kura_engine::doc::PortRef::Input { id: InputId(1) },
            ],
            seed: 0,
            enabled: true,
            meta: None,
        });
        g.next_id = 2;
        g.outputs[0].from = kura_engine::doc::PortRef::Node { id: NodeId(1) };

        // 1. start_batch は非対応生成器をレシピ検査で即時 Invalid 拒否する
        let bad_recipe = kura_engine::recipe::Recipe {
            name: format!("対話専用 {gen_id}"),
            description: String::new(),
            kind: kura_engine::recipe::RecipeKind::Each,
            graph: g.clone(),
            bindings: Vec::new(),
            ml_inputs: vec![kura_engine::recipe::MlInputSlot {
                slot: "subject_mask".into(),
                generator: gen_id.into(),
                params_json: json!({}),
                decode: DecodeOptions::default(),
            }],
            pre_steps: Vec::new(),
        };
        let bad_rec_id = env
            .lib
            .db()
            .write(move |tx| recipes::insert(tx, &bad_recipe, 1))
            .unwrap();
        let (item, _) = env.png(910);
        let err = start_batch(
            env.lib.db(),
            &env.jobs,
            &env.engine,
            &BatchRequest {
                source: RecipeSource::Recipe(bad_rec_id),
                items: vec![item],
                mode: BatchMode::Overwrite,
                include_drafts: false,
            },
        )
        .unwrap_err();
        assert!(
            matches!(err, crate::CoreError::Invalid(_)),
            "start_batch should reject {gen_id} as Invalid, got {err:?}"
        );

        // 2. 既に投入されたジョブの input_json が対話専用生成器を指していても、
        //    BatchHandler がデコード・ワーカー起動前に Unsupported で早期スキップする
        let ok_recipe = kura_engine::recipe::Recipe {
            name: format!("置換前 {gen_id}"),
            description: String::new(),
            kind: kura_engine::recipe::RecipeKind::Each,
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
        let ok_rec_id = env
            .lib
            .db()
            .write(move |tx| recipes::insert(tx, &ok_recipe, 1))
            .unwrap();
        let job_id = env.start(ok_rec_id, &[item], BatchMode::Overwrite, false);
        let gen_owned = gen_id.to_string();
        env.lib
            .db()
            .write(move |tx| {
                let raw: String =
                    tx.query_row("SELECT input_json FROM jobs WHERE id = ?1", [job_id], |r| {
                        r.get(0)
                    })?;
                let patched = raw.replace("vision.foreground/1", &gen_owned);
                assert_ne!(raw, patched);
                tx.execute(
                    "UPDATE jobs SET input_json = ?1 WHERE id = ?2",
                    params![patched, job_id],
                )?;
                Ok(())
            })
            .unwrap();

        env.jobs.start().unwrap();
        assert!(env.jobs.wait_idle(WAIT));
        let job = env.jobs.get(job_id).unwrap();
        assert_eq!(
            job.state,
            crate::jobs::JobState::Failed,
            "generator={gen_id}"
        );
        assert!(
            job.message
                .as_deref()
                .is_some_and(|m| m.contains("未対応の ML 生成器")),
            "unexpected error for {gen_id}: {:?} {:?}",
            job.message,
            job.error_code
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "対話専用生成器 {gen_id} でワーカーを起動してはならない"
        );
        assert_consistent(&env.lib);
    }
}

/// M32b-4: `hq-cutout-trim-png` スターターの一括実行（キャッシュミス → キャッシュヒット 0 回）・
/// エディタ登録済み `{"modelSha256":"<64-hex>"}` キャッシュとの 100% 共有・
/// `ModelUnavailable` 時のバッチスキップ＋`precheck.model_unavailable` 検知を検証する。
#[test]
fn m32b4_birefnet_starter_batch_cache_share_and_precheck_unavailable() {
    struct BiRefNetUnavailableProvider;
    impl crate::ml_worker::MlMaskProvider for BiRefNetUnavailableProvider {
        fn generate_mask(
            &self,
            _req: crate::ml_worker::MlMaskRequest,
            _mon: &dyn Monitor,
        ) -> std::result::Result<crate::ml_worker::MlMaskOutcome, crate::ml_worker::MlWorkerError>
        {
            Err(crate::ml_worker::MlWorkerError::ModelUnavailable {
                model_id: "coreml.birefnet/1".into(),
                corrupt: false,
                message: "BiRefNet モデルが未導入です（設定 › AIモデル から導入してください）"
                    .into(),
            })
        }
    }

    struct ModelsFactory {
        inner: FakeEngineFactory,
        mgr: Arc<crate::ml_models::MlModelManager>,
    }
    impl EngineFactory for ModelsFactory {
        fn runtime_config(&self) -> crate::edit::RuntimeConfig {
            self.inner.runtime_config()
        }
        fn codecs(&self, work_dir: &std::path::Path) -> CodecSet {
            self.inner.codecs(work_dir)
        }
        fn ml_mask_provider(&self) -> Option<Arc<dyn crate::ml_worker::MlMaskProvider>> {
            self.inner.ml_mask_provider()
        }
        fn ml_model_manager(&self) -> Option<Arc<crate::ml_models::MlModelManager>> {
            Some(self.mgr.clone())
        }
    }

    // 1. hq-cutout-trim-png スターター取り込み → 初回キャッシュミス（calls == 1）→
    //    edit_ml_assets の params_json == {"modelSha256":"<digest>"} → 別名再実行でキャッシュヒット（calls == 1 のまま）
    let (provider, calls) = FakeBatchMlProvider::fixed_box();
    let dir1 = tempfile::tempdir().unwrap();
    let lib1 = Arc::new(Library::create(&dir1.path().join("L1")).unwrap());
    let mgr1 = make_ready_birefnet_mgr(dir1.path());
    let factory1: Arc<dyn EngineFactory> = Arc::new(BatchModelsFactory {
        inner: FakeEngineFactory::default().with_ml_provider(Arc::new(provider)),
        mgr: mgr1,
        budget: None,
    });
    let engine1 = Arc::new(EngineServices::new(
        factory1,
        lib1.layout().staging_dir().join(ENGINE_WORK_DIR),
    ));
    let jobs1 = Arc::new(
        JobManager::new(
            lib1.clone(),
            vec![(JobKind::Batch, Arc::new(BatchHandler::new(engine1.clone())))],
            Arc::new(|_| {}),
        )
        .unwrap(),
    );
    let rt = engine1.runtime().unwrap().clone();
    let imported =
        super::starter_recipes::import_starter(lib1.db(), &rt, "hq-cutout-trim-png").unwrap();
    let bytes1 = sprite(501);
    let (item, _) = add_item(&lib1, &bytes1, "png", "item1");

    let job1 = start_batch(
        lib1.db(),
        &jobs1,
        &engine1,
        &BatchRequest {
            source: RecipeSource::Recipe(imported.id),
            items: vec![item],
            mode: BatchMode::SaveAs {
                name: "{名前}_bi1".into(),
            },
            include_drafts: false,
        },
    )
    .unwrap();
    jobs1.start().unwrap();
    assert!(jobs1.wait_idle(WAIT));
    assert_eq!(rows_of(&lib1, job1)[0].1, "saved");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let expected_sha = crate::ml_models::manifest::manifest(crate::ml_models::MlModelId::BiRefNet)
        .manifest_digest();
    let saved_params: String = lib1
        .db()
        .read(|c| {
            Ok(c.query_row(
                "SELECT params_json FROM edit_ml_assets WHERE generator = 'coreml.birefnet/1' LIMIT 1",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(
        saved_params,
        format!(r#"{{"modelSha256":"{expected_sha}"}}"#)
    );

    // エディタと同じ params_json で登録済みのため、2 回目の別名実行（同一元画像）はワーカー呼出 0 回で完了する
    let job2 = start_batch(
        lib1.db(),
        &jobs1,
        &engine1,
        &BatchRequest {
            source: RecipeSource::Recipe(imported.id),
            items: vec![item],
            mode: BatchMode::SaveAs {
                name: "{名前}_bi2".into(),
            },
            include_drafts: false,
        },
    )
    .unwrap();
    assert!(jobs1.wait_idle(WAIT));
    assert_eq!(rows_of(&lib1, job2)[0].1, "existing");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_consistent(&lib1);

    // 2. モデル未導入（ModelUnavailable）の事前チェック検知とバッチスキップ
    let unavail_dir = tempfile::tempdir().unwrap();
    let missing_mgr = Arc::new(crate::ml_models::MlModelManager::new(
        unavail_dir.path().join("missing-models"),
        Arc::new(crate::ml_models::NoopModelDownloader),
        Arc::new(crate::ml_models::NoopModelCompiler),
    ));
    let lib2 = Arc::new(Library::create(&unavail_dir.path().join("L2")).unwrap());
    let factory2: Arc<dyn EngineFactory> = Arc::new(ModelsFactory {
        inner: FakeEngineFactory::default().with_ml_provider(Arc::new(BiRefNetUnavailableProvider)),
        mgr: missing_mgr,
    });
    let engine2 = Arc::new(EngineServices::new(
        factory2,
        lib2.layout().staging_dir().join(ENGINE_WORK_DIR),
    ));
    let rt2 = engine2.runtime().unwrap().clone();
    let imported2 =
        super::starter_recipes::import_starter(lib2.db(), &rt2, "hq-cutout-trim-png").unwrap();
    let bytes2 = sprite(502);
    let (item2, _) = add_item(&lib2, &bytes2, "png", "item2");
    let cancel = AtomicBool::new(false);
    let pre = precheck::precheck(
        &lib2,
        &engine2,
        &BatchRequest {
            source: RecipeSource::Recipe(imported2.id),
            items: vec![item2],
            mode: BatchMode::Overwrite,
            include_drafts: false,
        },
        &precheck::PrecheckCx {
            canceled: &cancel,
            progress: &|_, _| {},
        },
    )
    .unwrap();
    assert!(
        pre.model_unavailable
            .as_deref()
            .is_some_and(|m| m.contains("BiRefNet") && m.contains("未導入")),
        "unexpected precheck.model_unavailable: {:?}",
        pre.model_unavailable
    );

    let jobs2 = Arc::new(
        JobManager::new(
            lib2.clone(),
            vec![(JobKind::Batch, Arc::new(BatchHandler::new(engine2.clone())))],
            Arc::new(|_| {}),
        )
        .unwrap(),
    );
    let job3 = start_batch(
        lib2.db(),
        &jobs2,
        &engine2,
        &BatchRequest {
            source: RecipeSource::Recipe(imported2.id),
            items: vec![item2],
            mode: BatchMode::Overwrite,
            include_drafts: false,
        },
    )
    .unwrap();
    jobs2.start().unwrap();
    assert!(jobs2.wait_idle(WAIT));
    let r3 = rows_of(&lib2, job3);
    assert_eq!(r3.len(), 1);
    assert_eq!(r3[0].1, "skipped", "{r3:?}");
    assert_eq!(r3[0].2.as_deref(), Some("ModelUnavailable"), "{r3:?}");
}

/// M32b-4 /tri-review 回帰（H3・M1・M3）：
/// - Vision + BiRefNet 混在レシピで BiRefNet がストレート RGBA8、Vision が乗算済み RGBA8 を受け取ること、
///   および複数スロット時のメモリ予算境界（`ml_extra_bytes`）を検証する。
/// - 非空 `paramsJson`（旧 digest・canvas/offset・未知キー）を事前チェック・実行時ともに `Unsupported` 拒否し台帳を汚さない。
/// - `ml_models == None`・`NotInstalled`・`Downloading`・`Corrupt` のとき、未キャッシュ行は描画/ワーカー 0 回で
///   `ModelUnavailable` スキップ＋事前チェック警告し、キャッシュ済み行は警告ゼロで完了する。
#[test]
fn m32b4_tri_review_batch_regressions() {
    use crate::ml_worker::{
        MlGeneratedMask, MlGenerator, MlMaskOutcome, MlMaskProvider, MlMaskRequest, MlWorkerError,
    };
    use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster};

    struct CapturingProvider {
        calls: AtomicUsize,
        seen: Mutex<Vec<(MlGenerator, [u8; 4])>>,
    }
    impl MlMaskProvider for CapturingProvider {
        fn generate_mask(
            &self,
            req: MlMaskRequest,
            _mon: &dyn Monitor,
        ) -> std::result::Result<MlMaskOutcome, MlWorkerError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let px = [
                req.rgba_premultiplied[0],
                req.rgba_premultiplied[1],
                req.rgba_premultiplied[2],
                req.rgba_premultiplied[3],
            ];
            self.seen.lock().unwrap().push((req.generator, px));
            let n = (req.width as usize) * (req.height as usize);
            let mut mask = vec![0u8; n];
            mask[0] = 255;
            let val = Value::Image(Arc::new(Image {
                px: Raster::from_rows(req.width, req.height, PixelFormat::Gray8, None, &mask)
                    .unwrap(),
                meta: ImageMeta::default(),
            }));
            let png_bytes = CodecSet::pinned()
                .encode_bytes(&val, "png", &json!({}), &NoMonitor)
                .unwrap()
                .0;
            Ok(MlMaskOutcome::Generated(MlGeneratedMask {
                png_bytes,
                width: req.width,
                height: req.height,
                non_zero_pixels: 1,
                os_version: "test".into(),
                compute_device: "test".into(),
                elapsed_ms: 1,
            }))
        }
    }

    let make_two_slot_recipe = |g1: &str, g2: &str| {
        let mut g = Graph::new_single();
        let d1 = kura_engine::recipe::ml_slot_digest("m1");
        let d2 = kura_engine::recipe::ml_slot_digest("m2");
        g.inputs.push(kura_engine::doc::InputSlot {
            id: InputId(1),
            role: kura_engine::doc::InputRole::Fixed { hash: d1 },
            decode: DecodeOptions::default(),
        });
        g.inputs.push(kura_engine::doc::InputSlot {
            id: InputId(2),
            role: kura_engine::doc::InputRole::Fixed { hash: d2 },
            decode: DecodeOptions::default(),
        });
        g.nodes.push(kura_engine::doc::Node {
            id: NodeId(1),
            op: "mask.erase".into(),
            v: 1,
            params: json!({ "opacity": 1.0 }),
            inputs: vec![
                kura_engine::doc::PortRef::Input { id: InputId(0) },
                kura_engine::doc::PortRef::Input { id: InputId(1) },
            ],
            seed: 0,
            enabled: true,
            meta: None,
        });
        g.nodes.push(kura_engine::doc::Node {
            id: NodeId(2),
            op: "mask.erase".into(),
            v: 1,
            params: json!({ "opacity": 1.0 }),
            inputs: vec![
                kura_engine::doc::PortRef::Node { id: NodeId(1) },
                kura_engine::doc::PortRef::Input { id: InputId(2) },
            ],
            seed: 0,
            enabled: true,
            meta: None,
        });
        g.next_id = 3;
        g.outputs[0].from = kura_engine::doc::PortRef::Node { id: NodeId(2) };
        kura_engine::recipe::Recipe {
            name: "mixed-ml".into(),
            description: String::new(),
            kind: kura_engine::recipe::RecipeKind::Each,
            graph: g,
            bindings: Vec::new(),
            ml_inputs: vec![
                kura_engine::recipe::MlInputSlot {
                    slot: "m1".into(),
                    generator: g1.into(),
                    params_json: json!({}),
                    decode: DecodeOptions::default(),
                },
                kura_engine::recipe::MlInputSlot {
                    slot: "m2".into(),
                    generator: g2.into(),
                    params_json: json!({}),
                    decode: DecodeOptions::default(),
                },
            ],
            pre_steps: Vec::new(),
        }
    };

    // --- (H3) 混在レシピのストレート / 乗算済み RGBA8 整合と複数スロット予算式 ---
    use super::batch::ml_extra_bytes;
    use crate::ml_models::MlModelId;
    let pixels = 100u64;
    assert_eq!(ml_extra_bytes(pixels, 1), pixels * 5);
    assert_eq!(ml_extra_bytes(pixels, 2), pixels * 10);

    let cap = Arc::new(CapturingProvider {
        calls: AtomicUsize::new(0),
        seen: Mutex::new(Vec::new()),
    });
    let dir = tempfile::tempdir().unwrap();
    let lib = Arc::new(Library::create(&dir.path().join("L")).unwrap());
    let mgr = make_ready_birefnet_mgr(dir.path());
    let factory: Arc<dyn EngineFactory> = Arc::new(BatchModelsFactory {
        inner: FakeEngineFactory::default().with_ml_provider(cap.clone()),
        mgr: mgr.clone(),
        budget: None,
    });
    let engine = Arc::new(EngineServices::new(
        factory,
        lib.layout().staging_dir().join(ENGINE_WORK_DIR),
    ));
    let jobs = Arc::new(
        JobManager::new(
            lib.clone(),
            vec![(JobKind::Batch, Arc::new(BatchHandler::new(engine.clone())))],
            Arc::new(|_| {}),
        )
        .unwrap(),
    );
    // 半透明画像 (r=200, g=100, b=50, a=128)
    let mut semi = vec![0u8; 8 * 8 * 4];
    for px in semi.as_chunks_mut::<4>().0 {
        px.copy_from_slice(&[200, 100, 50, 128]);
    }
    let semi_val = Value::Image(Arc::new(Image {
        px: Raster::from_rows(8, 8, PixelFormat::Rgba8, None, &semi).unwrap(),
        meta: ImageMeta::default(),
    }));
    let semi_png = CodecSet::pinned()
        .encode_bytes(&semi_val, "png", &json!({}), &NoMonitor)
        .unwrap()
        .0;
    let (item_semi, _) = add_item(&lib, &semi_png, "png", "semi");

    // 意図的に Vision を先、BiRefNet を後に並べて、インプレース乗算化順を検証する
    let mixed = make_two_slot_recipe("vision.foreground/1", "coreml.birefnet/1");
    let rec_mixed = lib
        .db()
        .write(move |tx| recipes::insert(tx, &mixed, 1))
        .unwrap();
    let job_m = start_batch(
        lib.db(),
        &jobs,
        &engine,
        &BatchRequest {
            source: RecipeSource::Recipe(rec_mixed),
            items: vec![item_semi],
            mode: BatchMode::SaveAs {
                name: "{名前}_mix".into(),
            },
            include_drafts: false,
        },
    )
    .unwrap();
    jobs.start().unwrap();
    assert!(jobs.wait_idle(WAIT));
    assert_eq!(rows_of(&lib, job_m)[0].1, "saved");
    let seen = cap.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0], (MlGenerator::BiRefNet, [200, 100, 50, 128]));
    assert_eq!(
        seen[1],
        (
            MlGenerator::Foreground,
            [
                ((200u16 * 128 + 127) / 255) as u8,
                ((100u16 * 128 + 127) / 255) as u8,
                ((50u16 * 128 + 127) / 255) as u8,
                128
            ]
        )
    );

    // --- (H3) 複数スロット予算不足の事前チェック検知（Rgba8 / Rgba16） ---
    let tight_dir = tempfile::tempdir().unwrap();
    let tight_lib = Arc::new(Library::create(&tight_dir.path().join("LT")).unwrap());
    let tight_mgr = make_ready_birefnet_mgr(tight_dir.path());
    // 64x64 = 4096 px; Rgba8 + 2 slots => 4096 * (4 + 10) = 57,344 B。
    // 予算を 40,000 B に絞ると単一スロット(36,864 B)より大きくても 2 スロットは TooLarge で拒否される。
    let tight_factory: Arc<dyn EngineFactory> = Arc::new(BatchModelsFactory {
        inner: FakeEngineFactory::default().with_ml_provider(cap.clone()),
        mgr: tight_mgr,
        budget: Some(40_000),
    });
    let tight_engine = Arc::new(EngineServices::new(
        tight_factory,
        tight_lib.layout().staging_dir().join(ENGINE_WORK_DIR),
    ));
    let mut big_buf = vec![255u8; 64 * 64 * 4];
    for i in (0..big_buf.len()).step_by(4) {
        big_buf[i] = (i % 251) as u8;
    }
    let big_png = CodecSet::pinned()
        .encode_bytes(
            &Value::Image(Arc::new(Image {
                px: Raster::from_rows(64, 64, PixelFormat::Rgba8, None, &big_buf).unwrap(),
                meta: ImageMeta::default(),
            })),
            "png",
            &json!({}),
            &NoMonitor,
        )
        .unwrap()
        .0;
    let (item_big, _) = add_item(&tight_lib, &big_png, "png", "big");
    let two_bi = make_two_slot_recipe("coreml.birefnet/1", "coreml.birefnet/1");
    let rec_two = tight_lib
        .db()
        .write(move |tx| recipes::insert(tx, &two_bi, 1))
        .unwrap();
    let cancel = AtomicBool::new(false);
    let pre_tight = precheck::precheck(
        &tight_lib,
        &tight_engine,
        &BatchRequest {
            source: RecipeSource::Recipe(rec_two),
            items: vec![item_big],
            mode: BatchMode::Overwrite,
            include_drafts: false,
        },
        &precheck::PrecheckCx {
            canceled: &cancel,
            progress: &|_, _| {},
        },
    )
    .unwrap();
    assert!(pre_tight.apply.is_empty());
    assert!(
        pre_tight.skips.iter().any(|g| g.code == "TooLarge"),
        "expected TooLarge skip for 2-slot recipe under tight budget: {:?}",
        pre_tight.skips
    );

    // --- (M1) 非空 paramsJson を事前チェック・バッチともに Unsupported 拒否し台帳無汚染 ---
    for (generator, bad_params) in [
        (
            "coreml.birefnet/1",
            json!({ "modelSha256": "a".repeat(64) }),
        ),
        (
            "coreml.birefnet/1",
            json!({ "canvas": [64, 64], "offset": [1, 2] }),
        ),
        ("vision.foreground/1", json!({ "unknown": true })),
        ("vision.person/1", json!({ "offset": [0, 0] })),
    ] {
        let mut g = Graph::new_single();
        g.inputs.push(kura_engine::doc::InputSlot {
            id: InputId(1),
            role: kura_engine::doc::InputRole::Fixed {
                hash: kura_engine::recipe::ml_slot_digest("m"),
            },
            decode: DecodeOptions::default(),
        });
        g.nodes.push(kura_engine::doc::Node {
            id: NodeId(1),
            op: "mask.erase".into(),
            v: 1,
            params: json!({ "opacity": 1.0 }),
            inputs: vec![
                kura_engine::doc::PortRef::Input { id: InputId(0) },
                kura_engine::doc::PortRef::Input { id: InputId(1) },
            ],
            seed: 0,
            enabled: true,
            meta: None,
        });
        g.next_id = 2;
        g.outputs[0].from = kura_engine::doc::PortRef::Node { id: NodeId(1) };
        let bad_rec = kura_engine::recipe::Recipe {
            name: "bad-params".into(),
            description: String::new(),
            kind: kura_engine::recipe::RecipeKind::Each,
            graph: g,
            bindings: Vec::new(),
            ml_inputs: vec![kura_engine::recipe::MlInputSlot {
                slot: "m".into(),
                generator: generator.into(),
                params_json: bad_params,
                decode: DecodeOptions::default(),
            }],
            pre_steps: Vec::new(),
        };
        let bad_id = lib
            .db()
            .write(move |tx| recipes::insert(tx, &bad_rec, 1))
            .unwrap();
        let pre_bad = precheck::precheck(
            &lib,
            &engine,
            &BatchRequest {
                source: RecipeSource::Recipe(bad_id),
                items: vec![item_semi],
                mode: BatchMode::Overwrite,
                include_drafts: false,
            },
            &precheck::PrecheckCx {
                canceled: &cancel,
                progress: &|_, _| {},
            },
        )
        .unwrap();
        assert!(
            pre_bad.skips.iter().any(|g| g.code == "Unsupported"),
            "{generator}: {:?}",
            pre_bad.skips
        );
        let calls_before = cap.calls.load(Ordering::SeqCst);
        let ml_before: i64 = lib
            .db()
            .read(|c| Ok(c.query_row("SELECT count(*) FROM edit_ml_assets", [], |r| r.get(0))?))
            .unwrap();
        let job_bad = start_batch(
            lib.db(),
            &jobs,
            &engine,
            &BatchRequest {
                source: RecipeSource::Recipe(bad_id),
                items: vec![item_semi],
                mode: BatchMode::Overwrite,
                include_drafts: false,
            },
        )
        .unwrap();
        assert!(jobs.wait_idle(WAIT));
        let rows_bad = rows_of(&lib, job_bad);
        assert_eq!(rows_bad[0].1, "skipped");
        assert_eq!(rows_bad[0].2.as_deref(), Some("Unsupported"));
        assert_eq!(cap.calls.load(Ordering::SeqCst), calls_before);
        let ml_after: i64 = lib
            .db()
            .read(|c| Ok(c.query_row("SELECT count(*) FROM edit_ml_assets", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(ml_after, ml_before);
    }

    // --- (M3) ml_models == None / Downloading / 未キャッシュスキップ & キャッシュ済み成功 ---
    // 1) item_v1 に v1 版（item_version_inputs 記録済み）を作り、モデル Ready 中に starter を SaveAs してキャッシュを温める。
    //    その後モデル削除して NotInstalled にしても、キャッシュ済み項目は precheck 警告ゼロ・ワーカー 0 回で成功する！
    let rt_lib = engine.runtime().unwrap().clone();
    let starter =
        super::starter_recipes::import_starter(lib.db(), &rt_lib, "hq-cutout-trim-png").unwrap();
    let mut noop_g = Graph::new_single();
    noop_g.nodes.push(kura_engine::doc::Node {
        id: NodeId(1),
        op: "adjust.exposure".into(),
        v: 1,
        params: json!({ "ev": 0.1 }),
        inputs: vec![kura_engine::doc::PortRef::Input { id: InputId(0) }],
        seed: 0,
        enabled: true,
        meta: None,
    });
    noop_g.next_id = 2;
    noop_g.outputs[0].from = kura_engine::doc::PortRef::Node { id: NodeId(1) };
    let exp_rec = kura_engine::recipe::Recipe {
        name: "exp-v1".into(),
        description: String::new(),
        kind: kura_engine::recipe::RecipeKind::Each,
        graph: noop_g,
        bindings: Vec::new(),
        ml_inputs: Vec::new(),
        pre_steps: Vec::new(),
    };
    let exp_id = lib
        .db()
        .write(move |tx| recipes::insert(tx, &exp_rec, 1))
        .unwrap();
    let mut v1_rgba = semi.clone();
    v1_rgba[0] = 201;
    let v1_png = CodecSet::pinned()
        .encode_bytes(
            &Value::Image(Arc::new(Image {
                px: Raster::from_rows(8, 8, PixelFormat::Rgba8, None, &v1_rgba).unwrap(),
                meta: ImageMeta::default(),
            })),
            "png",
            &json!({}),
            &NoMonitor,
        )
        .unwrap()
        .0;
    let (item_v1, _) = add_item(&lib, &v1_png, "png", "cached-v1");
    let job_v1 = start_batch(
        lib.db(),
        &jobs,
        &engine,
        &BatchRequest {
            source: RecipeSource::Recipe(exp_id),
            items: vec![item_v1],
            mode: BatchMode::Overwrite,
            include_drafts: false,
        },
    )
    .unwrap();
    assert!(jobs.wait_idle(WAIT));
    assert_eq!(rows_of(&lib, job_v1)[0].1, "saved");
    let job_warm = start_batch(
        lib.db(),
        &jobs,
        &engine,
        &BatchRequest {
            source: RecipeSource::Recipe(starter.id),
            items: vec![item_v1],
            mode: BatchMode::SaveAs {
                name: "{名前}_warm".into(),
            },
            include_drafts: false,
        },
    )
    .unwrap();
    assert!(jobs.wait_idle(WAIT));
    assert_eq!(rows_of(&lib, job_warm)[0].1, "saved");

    mgr.delete(MlModelId::BiRefNet).unwrap();
    let pre_cached = precheck::precheck(
        &lib,
        &engine,
        &BatchRequest {
            source: RecipeSource::Recipe(starter.id),
            items: vec![item_v1],
            mode: BatchMode::SaveAs {
                name: "{名前}_cached".into(),
            },
            include_drafts: false,
        },
        &precheck::PrecheckCx {
            canceled: &cancel,
            progress: &|_, _| {},
        },
    )
    .unwrap();
    assert_eq!(
        pre_cached.model_unavailable, None,
        "全適用候補がキャッシュ済みなら model_unavailable を出さない"
    );
    let calls_before_c = cap.calls.load(Ordering::SeqCst);
    let job_c = start_batch(
        lib.db(),
        &jobs,
        &engine,
        &BatchRequest {
            source: RecipeSource::Recipe(starter.id),
            items: vec![item_v1],
            mode: BatchMode::SaveAs {
                name: "{名前}_cached".into(),
            },
            include_drafts: false,
        },
    )
    .unwrap();
    assert!(jobs.wait_idle(WAIT));
    let rc = rows_of(&lib, job_c);
    assert!(rc[0].1 == "saved" || rc[0].1 == "existing", "{rc:?}");
    assert_eq!(cap.calls.load(Ordering::SeqCst), calls_before_c);

    // 2) Downloading（reserve_download 保持中）＋未キャッシュ画像 → precheck 警告 & ModelUnavailable スキップ（呼出 0 回）
    let (item_new, _) = add_item(&lib, &sprite(777), "png", "uncached-dl");
    let _dl_guard = mgr.reserve_download(MlModelId::BiRefNet).unwrap();
    let pre_dl = precheck::precheck(
        &lib,
        &engine,
        &BatchRequest {
            source: RecipeSource::Recipe(starter.id),
            items: vec![item_new],
            mode: BatchMode::Overwrite,
            include_drafts: false,
        },
        &precheck::PrecheckCx {
            canceled: &cancel,
            progress: &|_, _| {},
        },
    )
    .unwrap();
    assert!(
        pre_dl
            .model_unavailable
            .as_deref()
            .is_some_and(|m| m.contains("導入処理中")),
        "unexpected downloading warning: {:?}",
        pre_dl.model_unavailable
    );
    let calls_before_dl = cap.calls.load(Ordering::SeqCst);
    let job_dl = start_batch(
        lib.db(),
        &jobs,
        &engine,
        &BatchRequest {
            source: RecipeSource::Recipe(starter.id),
            items: vec![item_new],
            mode: BatchMode::Overwrite,
            include_drafts: false,
        },
    )
    .unwrap();
    assert!(jobs.wait_idle(WAIT));
    let rdl = rows_of(&lib, job_dl);
    assert_eq!(rdl[0].1, "skipped", "{rdl:?}");
    assert_eq!(rdl[0].2.as_deref(), Some("ModelUnavailable"), "{rdl:?}");
    assert_eq!(cap.calls.load(Ordering::SeqCst), calls_before_dl);
    drop(_dl_guard);

    // 2b) Busy（別プロセスが Level 2 EX ロック保持中）→ 中立な「別プロセスで処理中です」を返す（導入処理中ではない）
    {
        let lock_path = mgr.models_dir().join(".kura-model-coreml-birefnet-1.lock");
        let lock_file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .unwrap();
        lock_file.try_lock().unwrap();
        let busy_reason = super::batch::birefnet_unavailable_reason(&engine);
        assert!(
            busy_reason
                .as_deref()
                .is_some_and(|m| m.contains("別プロセスで処理中です") && !m.contains("導入処理中")),
            "unexpected busy reason: {busy_reason:?}"
        );
        let _ = lock_file.unlock();
    }

    // 3) ml_models == None のエンジンでも未キャッシュ BiRefNet は precheck 警告 & ModelUnavailable スキップ
    let none_env = BatchEnv::with_ml(cap.clone(), Hooks::default(), None);
    let none_rt = none_env.engine.runtime().unwrap().clone();
    let none_starter =
        super::starter_recipes::import_starter(none_env.lib.db(), &none_rt, "hq-cutout-trim-png")
            .unwrap();
    let (none_item, _) = none_env.png(888);
    let pre_none = precheck::precheck(
        &none_env.lib,
        &none_env.engine,
        &BatchRequest {
            source: RecipeSource::Recipe(none_starter.id),
            items: vec![none_item],
            mode: BatchMode::Overwrite,
            include_drafts: false,
        },
        &precheck::PrecheckCx {
            canceled: &cancel,
            progress: &|_, _| {},
        },
    )
    .unwrap();
    assert!(pre_none.model_unavailable.is_some());
    let job_none = none_env.run(none_starter.id, &[none_item], BatchMode::Overwrite);
    assert_done(&job_none);
    let r_none = none_env.rows(job_none.id);
    assert_eq!(r_none[0].1, "skipped");
    assert_eq!(r_none[0].2.as_deref(), Some("ModelUnavailable"));

    // 4) Vision スロットで MlWorkerError::Busy を受けた場合は ModelUnavailable ではなく failed(Busy)
    struct BusyVisionProvider;
    impl MlMaskProvider for BusyVisionProvider {
        fn generate_mask(
            &self,
            _req: MlMaskRequest,
            _mon: &dyn Monitor,
        ) -> std::result::Result<MlMaskOutcome, MlWorkerError> {
            Err(MlWorkerError::Busy("worker busy".into()))
        }
    }
    let busy_env = BatchEnv::with_ml(Arc::new(BusyVisionProvider), Hooks::default(), None);
    let mut vg = Graph::new_single();
    vg.inputs.push(kura_engine::doc::InputSlot {
        id: InputId(1),
        role: kura_engine::doc::InputRole::Fixed {
            hash: kura_engine::recipe::ml_slot_digest("subject_mask"),
        },
        decode: DecodeOptions::default(),
    });
    vg.nodes.push(kura_engine::doc::Node {
        id: NodeId(1),
        op: "mask.erase".into(),
        v: 1,
        params: json!({ "opacity": 1.0 }),
        inputs: vec![
            kura_engine::doc::PortRef::Input { id: InputId(0) },
            kura_engine::doc::PortRef::Input { id: InputId(1) },
        ],
        seed: 0,
        enabled: true,
        meta: None,
    });
    vg.next_id = 2;
    vg.outputs[0].from = kura_engine::doc::PortRef::Node { id: NodeId(1) };
    let v_rec = kura_engine::recipe::Recipe {
        name: "vision-busy".into(),
        description: String::new(),
        kind: kura_engine::recipe::RecipeKind::Each,
        graph: vg,
        bindings: Vec::new(),
        ml_inputs: vec![kura_engine::recipe::MlInputSlot {
            slot: "subject_mask".into(),
            generator: "vision.foreground/1".into(),
            params_json: json!({}),
            decode: DecodeOptions::default(),
        }],
        pre_steps: Vec::new(),
    };
    let v_rec_id = busy_env
        .lib
        .db()
        .write(move |tx| recipes::insert(tx, &v_rec, 1))
        .unwrap();
    let (v_item, _) = busy_env.png(889);
    let v_job = busy_env.run(v_rec_id, &[v_item], BatchMode::Overwrite);
    assert_done(&v_job);
    let v_rows = busy_env.rows(v_job.id);
    assert_eq!(v_rows[0].1, "failed", "{v_rows:?}");
    assert_eq!(v_rows[0].2.as_deref(), Some("Busy"), "{v_rows:?}");

    // 5) 全件がメモリ一時不足で Verdict::Unchecked(Busy) でも BiRefNet 未導入なら model_unavailable を返す
    let budget_lease = none_env
        .engine
        .runtime()
        .unwrap()
        .budget()
        .try_acquire(
            none_env.engine.runtime().unwrap().budget().total(),
            kura_engine::budget::Class::Interactive,
        )
        .unwrap()
        .unwrap();
    let pre_unchecked = precheck::precheck(
        &none_env.lib,
        &none_env.engine,
        &BatchRequest {
            source: RecipeSource::Recipe(none_starter.id),
            items: vec![none_item],
            mode: BatchMode::Overwrite,
            include_drafts: false,
        },
        &precheck::PrecheckCx {
            canceled: &cancel,
            progress: &|_, _| {},
        },
    )
    .unwrap();
    drop(budget_lease);
    assert!(
        !pre_unchecked.unchecked.is_empty(),
        "expected Unchecked(Busy): {:?}",
        pre_unchecked
    );
    assert!(
        pre_unchecked.model_unavailable.is_some(),
        "全件 Unchecked でも BiRefNet 未導入警告を返すこと"
    );
}
