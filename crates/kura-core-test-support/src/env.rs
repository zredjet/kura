//! `kura-core` 公開 API のみで構成した編集・保存テスト用ハーネス（`EditTestEnv` 等）。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kura_core::edit::anchors;
use kura_core::edit::retire::RetireHandler;
use kura_core::edit::save::{Base, EditHandler, SaveAction, SaveRequest, start_save};
use kura_core::edit::storage::EditorStorage;
use kura_core::edit::versions::{self, FileState, Head, Version};
use kura_core::edit::{ENGINE_WORK_DIR, EngineFactory, EngineServices, GcClock, GcHandler};
use kura_core::import::{ImportHandler, hash_file, mime_for};
use kura_core::jobs::{EventSink, JobEvent, JobKind, JobManager, JobRecord, JobState};
use kura_core::library::{IntegrityDepth, Library, check_integrity, ledger};
use kura_core::ml_models::{
    CompiledArtifactReceipt, InstallSource, InstalledReceipt, MlModelId, MlModelManager,
    ModelPackageFormat, manifest as ml_manifest,
};
use kura_engine::codec::{CodecSet, DecodeStamp};
use kura_engine::digest::canonical;
use kura_engine::doc::{DecodeOptions, FormatChoice, InputId};
use kura_engine::render::InputValue;
use kura_engine::testgen::InputGen;
use kura_engine::value::PixelFormat;
use kura_engine::{Digest, Engine, Graph, NoMonitor, Value};
use rusqlite::{Connection, params};
use serde_json::{Value as Json, json};

use crate::{FakeBackend, FakeEngineFactory};

pub const WAIT: Duration = Duration::from_secs(60);
pub const DAY: i64 = 24 * 60 * 60 * 1000;

/// ドット絵の PNG（固定の段で書いたもの）。
pub fn sprite(seed: u64) -> Vec<u8> {
    let value = InputGen::PixelSprite {
        w: 24,
        h: 20,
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

pub fn hash_of(bytes: &[u8]) -> [u8; 32] {
    *blake3::hash(bytes).as_bytes()
}

pub fn flip(axis: &str) -> (&'static str, Json) {
    ("image.flip", json!({ "axis": axis }))
}

pub fn doc(ops: &[(&'static str, Json)], to: Option<&str>) -> Graph {
    let mut g = Graph::new_single();
    for (op, params) in ops {
        g.push_linear(op, 1, params.clone(), 0).unwrap();
    }
    if let Some(format) = to {
        g.outputs[0].format = FormatChoice::To {
            format: format.into(),
            options: json!({}),
        };
    }
    g
}

pub fn render_png(png: &[u8], g: &Graph) -> Vec<u8> {
    let (value, _) = CodecSet::pinned()
        .decode(
            &mut std::io::Cursor::new(png),
            "png",
            &Default::default(),
            Engine::new().unwrap().limits(),
            &NoMonitor,
        )
        .unwrap();
    render_value_png(value, g, hash_of(png))
}

pub fn render_value_png(value: Value, g: &Graph, source: [u8; 32]) -> Vec<u8> {
    let engine = Engine::new().unwrap();
    let plan = engine
        .compile(g, &BTreeMap::from([(InputId(0), value.shape())]))
        .unwrap();
    let inputs = BTreeMap::from([(
        InputId(0),
        InputValue {
            value,
            source: Digest(source),
        },
    )]);
    let out = engine.render(&plan, &inputs, &NoMonitor).unwrap();
    CodecSet::pinned()
        .encode_bytes(&out.outputs[0].value, "png", &json!({}), &NoMonitor)
        .unwrap()
        .0
}

pub fn sink(events: &Arc<Mutex<Vec<JobEvent>>>) -> EventSink {
    let events = events.clone();
    Arc::new(move |e| events.lock().unwrap().push(e))
}

pub fn count(lib: &Library, sql: &str) -> i64 {
    lib.db()
        .read(|c| Ok(c.query_row(sql, [], |r| r.get(0))?))
        .unwrap()
}

pub fn one<T: rusqlite::types::FromSql>(lib: &Library, sql: &str, id: i64) -> T {
    lib.db()
        .read(|c| Ok(c.query_row(sql, [id], |r| r.get(0))?))
        .unwrap()
}

/// 画像のアイテム（最小行）を直接挿入する。
pub fn insert_item(conn: &Connection, id: i64, hash: [u8; 32]) -> i64 {
    conn.execute(
        "INSERT INTO items (id, hash, ext, kind, size_bytes, title, original_name, imported_at, updated_at)
         VALUES (?1, ?2, 'png', 'image', 1, 't', 't.png', 1, 1)",
        params![id, &hash[..]],
    )
    .unwrap();
    id
}

/// アンカーのファイルを台帳に登録して `edit_anchors` 行を挿入する。
#[allow(clippy::too_many_arguments)]
pub fn insert_anchor_row(
    tx: &Connection,
    source: [u8; 32],
    options: &DecodeOptions,
    decoded: &DecodeStamp,
    hash: [u8; 32],
    ext: &str,
    size: u64,
    now: i64,
) -> i64 {
    let blob = ledger::register(tx, &hash, ext, size, now).unwrap();
    let options_str = String::from_utf8(canonical(options).unwrap()).unwrap();
    let decoded_str = String::from_utf8(canonical(decoded).unwrap()).unwrap();
    let digest = anchors::options_digest(options).unwrap();
    tx.execute(
        "INSERT INTO edit_anchors (source_hash, options_digest, options, decoded, value_digest, blob_id, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            &source[..],
            &digest[..],
            options_str,
            decoded_str,
            &decoded.value_digest.0[..],
            blob,
            now
        ],
    )
    .unwrap();
    tx.last_insert_rowid()
}

/// `MlModelManager` のモデル配置先へテスト用ダミーの導入済みモデルを配置する。
pub fn install_fake_ready_model(mgr: &MlModelManager, id: MlModelId) -> InstalledReceipt {
    let m = ml_manifest(id);
    std::fs::create_dir_all(mgr.models_dir().join(id.slug())).unwrap();
    let target = mgr
        .models_dir()
        .join(id.slug())
        .join(m.manifest_digest_short());
    let _ = std::fs::remove_dir_all(&target);
    std::fs::create_dir_all(&target).unwrap();
    if m.format == ModelPackageFormat::PrecompiledMlModelC {
        for f in m.files {
            let fp = target.join(f.rel_path);
            std::fs::create_dir_all(fp.parent().unwrap()).unwrap();
            let file = std::fs::File::create(&fp).unwrap();
            file.set_len(f.size_bytes).unwrap();
        }
    } else {
        for b in m.bundles {
            let bdir = target.join(b.compiled_name);
            std::fs::create_dir_all(bdir.join("weights")).unwrap();
            std::fs::write(bdir.join("coremldata.bin"), b"coreml").unwrap();
            std::fs::write(bdir.join("model.mil"), b"mil").unwrap();
            std::fs::write(bdir.join("weights/weight.bin"), b"w").unwrap();
        }
    }
    let mut compiled_artifacts = Vec::new();
    let mut total_size = 0u64;
    for b in m.bundles {
        let bdir = target.join(b.compiled_name);
        let size: u64 = walkdir::WalkDir::new(&bdir)
            .into_iter()
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_file())
            .map(|e| e.metadata().map(|m| m.len()).unwrap_or(0))
            .sum();
        total_size = total_size.saturating_add(size);
        compiled_artifacts.push(CompiledArtifactReceipt {
            name: b.compiled_name.to_string(),
            sha256: "0".repeat(64),
        });
    }
    let receipt = InstalledReceipt {
        model_id: m.id.id().to_string(),
        manifest_digest: m.manifest_digest(),
        installed_at: kura_core::time::now_ms(),
        size_bytes: total_size,
        source: InstallSource::LocalImport,
        compiled_artifacts,
    };
    std::fs::write(
        target.join("installed.json"),
        serde_json::to_vec(&receipt).unwrap(),
    )
    .unwrap();
    receipt
}

/// 画像アイテムのファイルを置いて行を入れる。
pub fn add_item(lib: &Library, bytes: &[u8], ext: &str, title: &str) -> (i64, [u8; 32]) {
    let hash = hash_of(bytes);
    let path = lib.layout().content_path(&hash, ext);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, bytes).unwrap();
    let (ext, title, size) = (ext.to_string(), title.to_string(), bytes.len() as i64);
    let id = lib
        .db()
        .write(move |tx| {
            tx.execute(
                "INSERT INTO items (hash, ext, kind, mime, size_bytes, width, height, title, original_name, original_path,
                                    source_site, imported_at, updated_at, thumb_state, proxy_state, analysis_state)
                 VALUES (?1, ?2, 'image', ?3, ?4, 24, 20, ?5, ?5 || '.' || ?2, '/src/' || ?5, 'local', 1, 1, 'ready',
                         'not_needed', 'ready')",
                params![&hash[..], ext, mime_for(&ext), size, title],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .unwrap();
    (id, hash)
}

/// 音声アイテムのファイルを置いて行を入れる。
pub fn add_audio(lib: &Library, bytes: &[u8], ext: &str, title: &str) -> (i64, [u8; 32]) {
    let hash = hash_of(bytes);
    let path = lib.layout().content_path(&hash, ext);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, bytes).unwrap();
    let (ext, title, size) = (ext.to_string(), title.to_string(), bytes.len() as i64);
    let id = lib
        .db()
        .write(move |tx| {
            tx.execute(
                "INSERT INTO items (hash, ext, kind, mime, size_bytes, title, original_name, original_path,
                                    source_site, imported_at, updated_at, thumb_state, proxy_state, analysis_state)
                 VALUES (?1, ?2, 'audio', ?3, ?4, ?5, ?5 || '.' || ?2, '/src/' || ?5, 'local', 1, 1, 'ready',
                         'not_needed', 'ready')",
                params![&hash[..], ext, mime_for(&ext), size, title],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .unwrap();
    (id, hash)
}

pub fn head(lib: &Library, id: i64) -> Head {
    lib.db().read(|c| versions::head(c, id)).unwrap().unwrap()
}

pub fn base_of(lib: &Library, id: i64) -> Base {
    let h = head(lib, id);
    Base {
        hash: h.hash,
        version: h.version,
    }
}

pub fn versions_of(lib: &Library, id: i64) -> Vec<Version> {
    lib.db().read(|c| versions::list(c, id)).unwrap()
}

pub fn states(lib: &Library, id: i64) -> Vec<(i64, FileState)> {
    versions_of(lib, id)
        .iter()
        .map(|v| (v.version, v.file_state))
        .collect()
}

pub fn result_of(record: &JobRecord) -> Json {
    serde_json::from_str(record.result_json.as_deref().unwrap()).unwrap()
}

pub fn files(lib: &Library) -> Vec<String> {
    let root = lib.layout().files_dir();
    let mut out: Vec<String> = walkdir::WalkDir::new(&root)
        .into_iter()
        .map(|e| e.unwrap())
        .filter(|e| e.file_type().is_file())
        .map(|e| {
            e.path()
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    out.sort();
    out
}

pub fn staged(lib: &Library) -> Vec<PathBuf> {
    walkdir::WalkDir::new(lib.layout().staging_dir())
        .into_iter()
        .map(|e| e.unwrap())
        .filter(|e| e.file_type().is_file())
        .map(|e| e.path().to_path_buf())
        .collect()
}

pub fn assert_consistent(lib: &Library) {
    let report = check_integrity(lib.db(), lib.layout(), 0, IntegrityDepth::Startup).unwrap();
    assert_eq!(
        (
            report.missing_files,
            report.orphan_files,
            report.unreferenced_blobs
        ),
        (0, 0, 0),
        "{report:?}"
    );
    let blobs: Vec<(Vec<u8>, String)> = lib
        .db()
        .read(|c| {
            let mut stmt = c.prepare("SELECT hash, ext FROM blobs")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .unwrap();
    for (hash, ext) in blobs {
        let hash: [u8; 32] = hash.try_into().unwrap();
        let path = lib.layout().content_path(&hash, &ext);
        assert_eq!(hash_file(&path).unwrap(), hash, "{}", path.display());
    }
    assert_eq!(count(lib, "SELECT count(*) FROM ledger_pending"), 0);
    assert_eq!(staged(lib), Vec::<PathBuf>::new(), "staging に残骸がある");
    let broken = lib.db().read(versions::check_invariants).unwrap();
    assert!(broken.is_empty(), "{broken:?}");
    assert_eq!(
        count(
            lib,
            "SELECT count(*) FROM jobs WHERE kind IN ('edit', 'gc') AND state NOT IN ('done', 'failed', 'canceled')"
        ),
        0
    );
}

pub fn assert_done(record: &JobRecord) {
    assert_eq!(
        record.state,
        JobState::Done,
        "{:?} {:?}",
        record.message,
        record.error_code
    );
}

/// GC の時計（テストが決める）。
#[derive(Clone, Default)]
pub struct TestClock {
    fixed: Arc<Mutex<Option<i64>>>,
    backups: Arc<Mutex<Vec<i64>>>,
}

impl TestClock {
    pub fn gc(&self) -> GcClock {
        let (fixed, backups) = (self.fixed.clone(), self.backups.clone());
        GcClock::new(
            Arc::new(move || {
                fixed
                    .lock()
                    .unwrap()
                    .unwrap_or_else(kura_core::time::now_ms)
            }),
            Arc::new(move |_| Ok(backups.lock().unwrap().clone())),
        )
    }

    pub fn set(&self, now: Option<i64>) {
        *self.fixed.lock().unwrap() = now;
    }

    pub fn set_backups(&self, backups: &[i64]) {
        *self.backups.lock().unwrap() = backups.to_vec();
    }
}

/// 公開 API のみで構成する編集・保存テスト環境。
pub struct EditTestEnv {
    pub dir: tempfile::TempDir,
    pub lib: Arc<Library>,
    pub storage: EditorStorage,
    pub jobs: JobManager,
    pub events: Arc<Mutex<Vec<JobEvent>>>,
    pub engine: Arc<EngineServices>,
    pub clock: TestClock,
}

/// プロセス内で 1 度だけ `Library::create` で生成した移行済み DB バイト列をインメモリで保持する。
/// 生成用 `TempDir` は初期化直後に確実に破棄するため、`$TMPDIR` へ一時ディレクトリを一切リークさせない。
fn migrated_library_template_bytes() -> &'static [u8] {
    use std::sync::OnceLock;
    static TEMPLATE_BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    TEMPLATE_BYTES
        .get_or_init(|| {
            let dir = tempfile::tempdir().unwrap();
            let lib_dir = dir.path().join("template.kuralib");
            let lib = Library::create(&lib_dir).unwrap();
            let db_path = lib.layout().db_path();
            drop(lib);
            // 複製元に WAL/shm 残骸を残さないため DELETE モードへ切り替えて完全チェックポイント
            let conn = Connection::open(&db_path).unwrap();
            let _: String = conn
                .query_row("PRAGMA journal_mode = DELETE", [], |r| r.get(0))
                .unwrap();
            drop(conn);
            std::fs::read(&db_path).unwrap()
        })
        .as_slice()
}

/// 移行済みテンプレート DB バイト列を書き出してテスト用ライブラリを高速初期化する（`MigrationReport` 非依存のテスト専用）。
/// 既存ディレクトリと衝突する場合は `create_dir` の原子的チェックで panic し、所有権者のみ読み書き可（Unix `0600`）で
/// DB を作成して通常の `Library::open` 経路（WAL / PRAGMA / リーダー接続プール / ロック）で開く。
pub fn create_test_library(path: &std::path::Path) -> Library {
    use std::io::Write;
    let normalized = kura_core::library::normalize_library_path(path);
    if let Some(parent) = normalized.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    // 末端ディレクトリを原子的に確保して同時作成の競合を拒否
    std::fs::create_dir(&normalized).unwrap_or_else(|e| {
        panic!(
            "create_test_library の作成先がすでに存在するか作成できません ({}): {e}",
            normalized.display()
        )
    });
    for sub in kura_core::library::SUBDIRS {
        std::fs::create_dir_all(normalized.join(sub)).unwrap();
    }
    let dst_db = normalized.join(kura_core::library::DB_FILE);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&dst_db).unwrap();
    f.write_all(migrated_library_template_bytes()).unwrap();
    f.flush().unwrap();
    drop(f);
    Library::open(&normalized).unwrap()
}

impl EditTestEnv {
    pub fn new() -> Self {
        Self::with_factory(Arc::new(FakeEngineFactory::default()))
    }

    pub fn with(factory: FakeEngineFactory) -> Self {
        Self::with_factory(Arc::new(factory))
    }

    pub fn with_factory(factory: Arc<dyn EngineFactory>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let lib = Arc::new(create_test_library(&dir.path().join("L")));
        let engine = Arc::new(EngineServices::new(
            factory,
            lib.layout().staging_dir().join(ENGINE_WORK_DIR),
        ));
        let clock = TestClock::default();
        let handler = EditHandler::new(engine.clone()).with_gc(clock.gc());
        let gc = GcHandler::new(engine.clone(), clock.gc());
        let retire = RetireHandler::new(engine.clone());
        let events = Arc::new(Mutex::new(Vec::new()));
        let jobs = JobManager::new(
            lib.clone(),
            vec![
                (JobKind::Edit, Arc::new(handler)),
                (JobKind::Gc, Arc::new(gc)),
                (JobKind::Retire, Arc::new(retire)),
                (
                    JobKind::Import,
                    Arc::new(ImportHandler::new(Arc::new(FakeBackend))),
                ),
            ],
            sink(&events),
        )
        .unwrap();
        jobs.start().unwrap();
        let storage = lib.editor_storage();
        Self {
            dir,
            lib,
            storage,
            jobs,
            events,
            engine,
            clock,
        }
    }

    pub fn gc_at(&self, now: Option<i64>) -> JobRecord {
        self.clock.set(Some(
            now.unwrap_or_else(|| kura_core::time::now_ms() + 8 * DAY),
        ));
        let id = self.jobs.enqueue(JobKind::Gc, "{}".into()).unwrap();
        assert!(self.jobs.wait_idle(WAIT));
        self.clock.set(None);
        self.jobs.get(id).unwrap()
    }

    pub fn gc(&self) -> Json {
        let record = self.gc_at(None);
        assert_done(&record);
        result_of(&record)
    }

    pub fn png(&self, seed: u64) -> (i64, [u8; 32], Vec<u8>) {
        let bytes = sprite(seed);
        let (id, hash) = add_item(&self.lib, &bytes, "png", &format!("絵{seed}"));
        (id, hash, bytes)
    }

    pub fn start(&self, item_id: i64, base: Base, action: SaveAction) -> i64 {
        start_save(
            self.lib.db(),
            &self.jobs,
            &SaveRequest {
                item_id,
                base,
                action,
            },
        )
        .unwrap()
    }

    pub fn save(&self, item_id: i64, base: Base, action: SaveAction) -> JobRecord {
        let id = self.start(item_id, base, action);
        assert!(self.jobs.wait_idle(WAIT));
        self.jobs.get(id).unwrap()
    }

    pub fn count(&self, sql: &str) -> i64 {
        count(&self.lib, sql)
    }
}

impl Default for EditTestEnv {
    fn default() -> Self {
        Self::new()
    }
}
