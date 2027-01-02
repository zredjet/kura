//! 貸した入力（`EngineServices::lend_input`）のホワイトボックス `Stage::Admit` 検証（S24）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use kura_engine::codec::{CodecEnv, CodecSet, Decoder, ReadSeek, Tier};
use kura_engine::doc::DecodeOptions;
use kura_engine::{Digest, EngineError, Graph, Limits, Monitor, NoMonitor, Shape, Value};
use rusqlite::params;
use serde_json::json;

use super::save::{SaveAction, Stage};
use super::save_stream_tests::add_audio;
use super::save_tests::{Env, WAIT, assert_consistent, assert_done, base_of, hash_of, result_of};
use super::services::fake::FakeEngineFactory;
use crate::library::Library;

/// 16 コアの Mac（`pool_sizes(16)`：プレビュー 4・一括 12）・予算 1 GiB・固定の段のセット。
struct SixteenCores;

impl super::services::EngineFactory for SixteenCores {
    fn runtime_config(&self) -> super::RuntimeConfig {
        let (preview, bulk) = super::pool_sizes(16);
        super::RuntimeConfig {
            cores: Some(16),
            preview_threads: Some(preview),
            bulk_threads: Some(bulk),
            budget: Some(1 << 30),
            ..super::RuntimeConfig::default()
        }
    }

    fn codecs(&self, _work_dir: &std::path::Path) -> CodecSet {
        CodecSet::pinned()
    }
}

/// `channels` チャンネル・`frames` フレームの 16 ビット WAV（決まった形の波）。
fn wide_wav_bytes(rate: u32, channels: u16, frames: u64) -> Vec<u8> {
    let block = u32::from(channels) * 2;
    let data = frames * u64::from(block);
    let mut b = Vec::with_capacity(44 + data as usize);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&u32::try_from(36 + data).unwrap().to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&channels.to_le_bytes());
    b.extend_from_slice(&rate.to_le_bytes());
    b.extend_from_slice(&(rate * block).to_le_bytes());
    b.extend_from_slice(&u16::try_from(block).unwrap().to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&u32::try_from(data).unwrap().to_le_bytes());
    let mut period = Vec::with_capacity(2_000 * block as usize);
    for i in 0..2_000u64 {
        for ch in 0..u64::from(channels) {
            period.extend_from_slice(&((((i + 7 * ch) % 2_000) as i16) - 1_000).to_le_bytes());
        }
    }
    while (b.len() as u64) < 44 + data {
        let rest = (44 + data - b.len() as u64) as usize;
        b.extend_from_slice(&period[..rest.min(period.len())]);
    }
    b
}

/// 再現しない読み取り側として WAV を読むテスト用デコーダ（Platform/External 相当）。
struct UnreproducibleWavDecoder {
    inner: Arc<dyn Decoder>,
    decodes: Arc<std::sync::atomic::AtomicU64>,
}

impl Decoder for UnreproducibleWavDecoder {
    fn id(&self) -> &'static str {
        "unreproducible-wav-dec/1"
    }
    fn tier(&self) -> Tier {
        Tier::External
    }
    fn reproducible(&self) -> bool {
        false
    }
    fn env(&self) -> Option<CodecEnv> {
        self.inner.env()
    }
    fn can_decode(&self, format: &str) -> bool {
        format == "wav"
    }
    fn shape(
        &self,
        r: &mut dyn ReadSeek,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
    ) -> Result<Shape, EngineError> {
        self.inner.shape(r, format, opts, limits)
    }
    fn decode(
        &self,
        r: &mut dyn ReadSeek,
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        mon: &dyn Monitor,
    ) -> Result<Value, EngineError> {
        self.decodes.fetch_add(1, Ordering::SeqCst);
        self.inner.decode(r, format, opts, limits, mon)
    }
    fn decode_stream(
        &self,
        r: &mut (dyn ReadSeek + Send),
        format: &str,
        opts: &DecodeOptions,
        limits: &Limits,
        shape: &Shape,
        out: &mut kura_engine::codec::DecodeOut<'_>,
        mon: &dyn Monitor,
    ) -> Result<(), EngineError> {
        self.decodes.fetch_add(1, Ordering::SeqCst);
        self.inner
            .decode_stream(r, format, opts, limits, shape, out, mon)
    }
}

fn unreproducible_wav_codecs(decodes: &Arc<std::sync::atomic::AtomicU64>) -> CodecSet {
    let pinned = CodecSet::pinned();
    let probe = Shape::Audio {
        rate: 8_000,
        channels: 1,
        frames: kura_engine::Dim::Exact(1),
    };
    let wav_dec = pinned.decoders_for("wav")[0].clone();
    let mut set = CodecSet::default();
    set.add_decoder(Arc::new(UnreproducibleWavDecoder {
        inner: wav_dec,
        decodes: decodes.clone(),
    }))
    .unwrap();
    set.add_encoder(pinned.encoder("wav", &probe).unwrap().clone())
        .unwrap();
    set
}

fn lend_unreproducible_work_input(
    env: &Env,
    item_id: i64,
    hash: [u8; 32],
    session: &str,
) -> std::path::PathBuf {
    use super::audio_source::{
        WorkCx, lent_input, make_work, open_work, read_shape_staged, work_input,
    };
    let path = env.lib.layout().content_path(&hash, "wav");
    let codecs = env.engine.codecs();
    let runtime = env.engine.runtime().unwrap().clone();
    let opts = DecodeOptions::default();
    let limits = Limits::default();
    let cx = WorkCx {
        runtime: &runtime,
        codecs: &codecs,
        store: env.engine.work_pcm(),
        path: &path,
        source: Digest(hash),
        format: "wav",
        opts: &opts,
        limits: &limits,
        mon: &NoMonitor,
    };
    let (shape, picked) = read_shape_staged(&cx, None).unwrap().unwrap();
    let handle = make_work(&cx, shape, picked).unwrap();
    let opened_work = open_work(
        handle,
        &limits,
        runtime.preview_threads(),
        runtime.budget().total(),
    )
    .unwrap();
    let work_path = opened_work.work.path().to_path_buf();
    let opened = work_input(opened_work, Digest(hash)).unwrap();
    let opt_digest = super::anchors::options_digest(&opts).unwrap();
    let lent = lent_input(
        &super::audio_source::LendCx {
            item_id,
            source: Digest(hash),
            format: "wav",
            options_digest: opt_digest,
            anchor: None,
        },
        &opened.input,
        &opened.info,
    )
    .expect("作業用ファイルから開いた入力は貸せる");
    env.engine.lend_input(session, lent);
    work_path
}

/// 貸したソースの LRU（M13 段 4C）：エディタのプレビュー式（96 MiB）で開いて `lend_input` したソースは、
/// 保存の式（72 MiB）ではなく貸したソースの上限どおりに `Stage::Admit` で見積もられる。
#[test]
fn lent_source_lru_is_counted_at_its_cap() {
    use kura_engine::value::{AUDIO_CHUNK, Chunk};
    const C: u64 = AUDIO_CHUNK as u64;
    const CHANNELS: u16 = 24;
    let frames = 16 * C;
    let bytes = wide_wav_bytes(8_000, CHANNELS, frames);

    let dir = tempfile::tempdir().unwrap();
    let lib = Arc::new(Library::create(&dir.path().join("L")).unwrap());
    let engine = Arc::new(super::EngineServices::new(
        Arc::new(SixteenCores),
        lib.layout().staging_dir().join(super::ENGINE_WORK_DIR),
    ));
    let seen: Arc<Mutex<Vec<(u64, bool)>>> = Arc::default();
    let log = seen.clone();
    engine.set_hook(Some(Arc::new(move |stage| {
        if let Stage::Admit { resident, promote } = stage {
            log.lock().unwrap().push((resident, promote));
        }
    })));
    let jobs = crate::jobs::JobManager::new(
        lib.clone(),
        vec![(
            crate::jobs::JobKind::Edit,
            Arc::new(super::EditHandler::new(engine.clone())),
        )],
        Arc::new(|_| {}),
    )
    .unwrap();
    jobs.start().unwrap();
    let (id, hash) = add_audio(&lib, &bytes, "wav", "wide");
    let (_, stamp) = CodecSet::pinned()
        .decode(
            &mut std::io::Cursor::new(&bytes),
            "wav",
            &Default::default(),
            &Default::default(),
            &NoMonitor,
        )
        .unwrap();
    let decoder = stamp.codec.clone();
    let digest = stamp.value_digest.0.to_vec();
    lib.db()
        .write(move |tx| {
            tx.execute(
                "INSERT INTO media_facts (blob_id, state, decoder, reproducible, value_digest, facts_v, analyzed_at)
                 SELECT blob_id, 'ok', ?2, 1, ?3, 1, 1 FROM items WHERE id = ?1",
                params![id, decoder, digest],
            )?;
            Ok(())
        })
        .unwrap();

    let codecs = engine.codecs();
    let runtime = engine.runtime().unwrap().clone();
    let opts = DecodeOptions::default();
    let facts = lib
        .db()
        .read(|c| Ok(super::audio_source::read_facts_stamp(c, &hash)?))
        .unwrap();
    let opened = super::audio_source::open_lazy(&super::audio_source::LazyCx {
        codecs: &codecs,
        original: &lib.layout().content_path(&hash, "wav"),
        source: Digest(hash),
        format: "wav",
        opts: &opts,
        anchor: None,
        facts: facts.as_ref(),
        limits: &Limits::default(),
        threads: runtime.preview_threads(),
        budget_total: runtime.budget().total(),
        mon: &NoMonitor,
    })
    .unwrap()
    .expect("WAV は遅延ソースで開く");
    let cap = match &opened.input.value {
        Value::Audio(a) => match a.chunk(0, 0).unwrap() {
            Chunk::Source(r) => r.src.resident_bytes(),
            other => panic!("unexpected chunk: {other:?}"),
        },
        _ => panic!("not audio"),
    };
    let chunk = C * u64::from(CHANNELS) * 4;
    assert_eq!(cap, 16 * chunk);
    let (_, bulk) = super::pool_sizes(16);
    assert!(cap > (64u64 << 20).max(bulk as u64 * chunk));
    let opt_digest = super::anchors::options_digest(&opts).unwrap();
    let lent = super::audio_source::lent_input(
        &super::audio_source::LendCx {
            item_id: id,
            source: Digest(hash),
            format: "wav",
            options_digest: opt_digest,
            anchor: None,
        },
        &opened.input,
        &opened.info,
    )
    .expect("facts 付き WAV は貸せる");
    engine.lend_input("ed-1", lent);

    let mut g = Graph::new_single();
    g.push_linear("audio.trim", 1, json!({ "start": 0, "end": C }), 0)
        .unwrap();
    let job = super::start_save(
        lib.db(),
        &jobs,
        &super::SaveRequest {
            item_id: id,
            base: base_of(&lib, id),
            action: SaveAction::Overwrite { graph: g },
        },
    )
    .unwrap();
    assert!(jobs.wait_idle(WAIT));
    assert_done(&jobs.get(job).unwrap());
    let admits = seen.lock().unwrap().clone();
    assert_eq!(admits.len(), 1, "{admits:?}");
    assert!(
        admits[0].0 >= cap,
        "保存の見積もりのソース LRU（{}）が貸したソースの上限（{cap}）より小さい",
        admits[0].0
    );
    engine.withdraw_input("ed-1");
}

/// S24（ホワイトボックス `Stage::Admit`）：再現しない読み取り側の作業用ファイルを `lend_input` で貸したとき、
/// 1 回目のみ `promote = true`（`created`）、2 回目は `promote = false`（`used`）で再デコード 0 であること。
#[test]
fn s24_lent_unreproducible_work_file_promote_admit_flag_once() {
    use kura_engine::value::AUDIO_CHUNK;
    const C: u64 = AUDIO_CHUNK as u64;
    let decodes = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let codecs = Arc::new(Mutex::new(unreproducible_wav_codecs(&decodes)));
    let env = Env::with(
        FakeEngineFactory::with_codecs(codecs).with_budget(128 << 20),
        None,
    );
    let admits: Arc<Mutex<Vec<(u64, bool)>>> = Arc::default();
    let log = admits.clone();
    env.engine.set_hook(Some(Arc::new(move |stage| {
        if let Stage::Admit { resident, promote } = stage {
            log.lock().unwrap().push((resident, promote));
        }
    })));
    let bytes = wide_wav_bytes(8_000, 1, 129 * C);
    let (id, hash) = add_audio(&env.lib, &bytes, "wav", "long");
    let _work_path = lend_unreproducible_work_input(&env, id, hash, "ed-promote");
    assert_eq!(decodes.load(Ordering::SeqCst), 1);

    let mut g1 = Graph::new_single();
    g1.push_linear("audio.gain", 1, json!({ "db": -3.0 }), 0)
        .unwrap();
    let r1 = env.overwrite(id, g1);
    assert_done(&r1);
    assert_eq!(result_of(&r1)["anchor"], "created");

    let mut g2 = Graph::new_single();
    g2.push_linear("audio.gain", 1, json!({ "db": -2.0 }), 0)
        .unwrap();
    let r2 = env.overwrite(id, g2);
    assert_done(&r2);
    assert_eq!(result_of(&r2)["anchor"], "used");

    let promoted: Vec<bool> = admits.lock().unwrap().iter().map(|(_, p)| *p).collect();
    assert_eq!(promoted, [true, false], "2 回目は昇格しない");
    assert_eq!(decodes.load(Ordering::SeqCst), 1, "保存は元を読み直さない");
    env.engine.withdraw_input("ed-promote");
    assert_eq!(env.engine.work_pcm().usage(), (0, 0));
    assert_consistent(&env.lib);
}

/// S24（ホワイトボックス `Stage::Admit`・保存途中のエディタ閉鎖）：保存が貸した作業用ファイルを借りた直後に
/// `withdraw_input` しても、保存が借りている作業用ファイルは保存完了まで残り、昇格して書き終えた後に消える。
#[test]
fn s24_closing_the_editor_mid_save_keeps_the_lent_work_file() {
    use kura_engine::value::AUDIO_CHUNK;
    const C: u64 = AUDIO_CHUNK as u64;
    let decodes = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let codecs = Arc::new(Mutex::new(unreproducible_wav_codecs(&decodes)));
    let env = Env::with(
        FakeEngineFactory::with_codecs(codecs).with_budget(128 << 20),
        None,
    );
    let (reached_tx, reached_rx) = mpsc::channel::<()>();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let (reached, go) = (Mutex::new(reached_tx), Mutex::new(go_rx));
    let armed = AtomicBool::new(true);
    env.engine.set_hook(Some(Arc::new(move |stage| {
        if matches!(stage, Stage::Admit { .. }) && armed.swap(false, Ordering::SeqCst) {
            reached.lock().unwrap().send(()).unwrap();
            let _ = go.lock().unwrap().recv();
        }
    })));
    let bytes = wide_wav_bytes(8_000, 1, 129 * C);
    let (id, hash) = add_audio(&env.lib, &bytes, "wav", "long");
    let work_path = lend_unreproducible_work_input(&env, id, hash, "ed-mid");
    let work_hash = hash_of(&std::fs::read(&work_path).unwrap());

    let mut g = Graph::new_single();
    g.push_linear("audio.gain", 1, json!({ "db": -3.0 }), 0)
        .unwrap();
    let job = env.start(
        id,
        base_of(&env.lib, id),
        SaveAction::Overwrite { graph: g },
    );
    reached_rx
        .recv_timeout(WAIT)
        .expect("保存が貸した入力を借りた");
    env.engine.withdraw_input("ed-mid");
    assert!(work_path.exists(), "保存が借りている作業用ファイルは残る");
    assert_eq!(env.engine.work_pcm().usage().0, 1);
    go_tx.send(()).unwrap();

    assert!(env.jobs.wait_idle(WAIT));
    let record = env.jobs.get(job).unwrap();
    assert_done(&record);
    assert_eq!(result_of(&record)["anchor"], "created");
    assert_eq!(decodes.load(Ordering::SeqCst), 1);
    let opt_digest = super::anchors::options_digest(&DecodeOptions::default()).unwrap();
    let a = env
        .lib
        .db()
        .read(move |c| super::anchors::find(c, &hash, &opt_digest))
        .unwrap()
        .expect("アンカーが作られた");
    assert_eq!(a.hash, work_hash);
    assert_eq!(env.engine.work_pcm().usage(), (0, 0));
    assert!(!work_path.exists());
    assert_consistent(&env.lib);
}
