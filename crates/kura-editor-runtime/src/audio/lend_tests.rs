//! 保存に貸す入力（S24。M13 段 4C。docs/editing.md §14・§12.12）：音声のエディタは、遅延で開いた入力のうち読み取りの記録が
//! 分かるもの（WAV・AIFF の直接読み・作業用のファイル・アンカー）を開いたときに保存に貸し（`EngineServices::lend_input`）、
//! 閉じると引き上げる（`withdraw_input`）。保存は貸した入力を使い、元を読み直さない（段 3 の S21 をエディタの経路で回す）。

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use kura_engine::audio::source::SourceStats;
use kura_engine::codec::CodecSet;
use kura_engine::codec::wav;
use kura_engine::doc::{DecodeOptions, FormatChoice};
use kura_engine::testgen::InputGen;
use kura_engine::value::Chunk;
use kura_engine::{Digest, Dim, NoMonitor, Shape, Value};
use rusqlite::params;
use serde_json::json;

use super::session_tests::*;
use super::work_tests::{Stage, Staged, pinned_decoder, plain_wav_bytes};
use crate::{SaveMode, Step, Viewport, close, save};
use kura_core::edit::anchors::options_digest;
use kura_core::edit::services::{LentAnchor, LentInput};
use kura_core::edit::versions;
use kura_core::jobs::JobState;
use kura_core::library::Library;

const WAIT: Duration = Duration::from_secs(120);

/// 元の内容の事実の行を置く（解析のジョブの代わり。固定の段で読んだ記録）。
fn place_facts(lib: &Library, id: i64, bytes: &[u8], format: &str) {
    let (_, stamp) = CodecSet::pinned()
        .decode(
            &mut std::io::Cursor::new(bytes),
            format,
            &Default::default(),
            &Default::default(),
            &NoMonitor,
        )
        .unwrap();
    let digest = stamp.value_digest.0.to_vec();
    let decoder = stamp.codec.clone();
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
}

/// アイテム `id`（元の内容 `hash`・既定の読み方）について、エディタが貸している入力（なければ None）。
fn lent(env: &Env, id: i64, hash: &[u8; 32]) -> Option<LentInput> {
    let digest = Digest(options_digest(&DecodeOptions::default()).unwrap());
    env.engine.borrow_input(id, hash, &digest)
}

fn hash_of(bytes: &[u8]) -> [u8; 32] {
    *blake3::hash(bytes).as_bytes()
}

/// 遅延の値のソースの統計（最初のチャンクのソース）。
fn source_stats(value: &Value) -> SourceStats {
    let Value::Audio(a) = value else {
        panic!("音声ではありません")
    };
    match a.chunk(0, 0).unwrap() {
        Chunk::Source(r) => r.src.stats(),
        other => panic!("遅延の値ではありません: {other:?}"),
    }
}

/// 保存を投入して終わるまで待ち、成功を確認する。
fn save_and_wait(env: &Env, session: &str, format: Option<FormatChoice>) -> serde_json::Value {
    let job = save(&env.env(), session, SaveMode::Overwrite, format)
        .unwrap()
        .job;
    assert!(env.jobs.wait_idle(WAIT));
    let record = env.jobs.get(job).unwrap();
    assert_eq!(record.state, JobState::Done, "{:?}", record.message);
    record
        .result_json
        .as_deref()
        .and_then(|r| serde_json::from_str(r).ok())
        .unwrap_or(serde_json::Value::Null)
}

/// アイテムの今のファイルのバイト列。
fn saved_bytes(env: &Env, id: i64) -> Vec<u8> {
    let head = env
        .lib
        .db()
        .read(|c| versions::head(c, id))
        .unwrap()
        .unwrap();
    std::fs::read(env.lib.layout().content_path(&head.hash, &head.ext)).unwrap()
}

fn gain() -> Vec<Step> {
    vec![add(0, "audio.gain", json!({ "db": -3.0 }))]
}

/// S24（WAV）：記録の分かる WAV を遅延で開いたエディタは、入力を照合済み（`verified`）で貸す。保存は貸した入力（エディタの
/// ソース）を通り、元を読み直さない（ソースから読んだチャンクが増えない・照合の回もない）。結果は貸さないときとバイト単位で同じ。
/// 閉じると貸し出しが消える。
#[test]
fn s24_lent_wav_is_not_read_again() {
    lent_wav_is_not_read_again(3 * C + 17, 41);
}

/// S24 の、ソースの LRU にストリーミング用の領域を取れる長さ（4 チャンク以上）。上限が全体の値で上限に達する短い WAV は全チャンクが主の段に
/// 入るので、保存も読み直さない（段 7 の検証後の修正）。
#[test]
fn s24_lent_wav_of_many_chunks_is_not_read_again() {
    lent_wav_is_not_read_again(6 * C + 17, 42);
}

fn lent_wav_is_not_read_again(frames: u64, seed: u64) {
    let bytes = noise_wav(8_000, 2, frames, seed);
    let hash = hash_of(&bytes);

    let env = Env::new();
    env.jobs.start().unwrap();
    let id = add_audio(&env.lib, &bytes, "wav");
    place_facts(&env.lib, id, &bytes, "wav");
    let opened = env.open(id);
    let s = opened.session.clone();
    assert!(opened.source.audio.as_ref().unwrap().lazy);
    let l = lent(&env, id, &hash).expect("記録の分かる WAV は貸す");
    assert!(
        l.verified,
        "内容のハッシュの名前のファイル・同じデコーダの記録は照合済み"
    );
    assert!(l.work.is_none());
    assert!(matches!(l.anchor, LentAnchor::None));
    assert_eq!((l.item_id, l.format.as_str()), (id, "wav"));
    assert_eq!(l.decoded.codec, wav::DEC_ID);
    let (input, _) = env.editor(&s).published_input().unwrap();
    assert!(l.value == input, "貸すのはエディタの入力（同じソース）");

    env.step(&s, gain(), &Viewport::audio_idle());
    let before = source_stats(&input);
    save_and_wait(&env, &s, None);
    let after = source_stats(&input);
    assert_eq!(after.reads, before.reads, "保存は元を読み直さない");
    assert!(after.hits > before.hits, "保存は貸した入力を通った");
    let got = saved_bytes(&env, id);

    // 貸さないとき：同じ元・同じ編集操作で、貸し出しを引き上げてから保存する
    let other = Env::new();
    other.jobs.start().unwrap();
    let oid = add_audio(&other.lib, &bytes, "wav");
    place_facts(&other.lib, oid, &bytes, "wav");
    let o = other.open(oid);
    other.engine.withdraw_input(&o.session);
    assert!(lent(&other, oid, &hash).is_none());
    let (other_input, _) = other.editor(&o.session).published_input().unwrap();
    other.step(&o.session, gain(), &Viewport::audio_idle());
    let other_before = source_stats(&other_input);
    save_and_wait(&other, &o.session, None);
    assert_eq!(
        source_stats(&other_input).hits,
        other_before.hits,
        "貸さなければ保存は自分で元を開く"
    );
    assert!(
        got == saved_bytes(&other, oid),
        "貸したときと貸さないときでバイト列が違う"
    );

    // 閉じると引き上げる
    close(&env.engine, &s);
    assert!(lent(&env, id, &hash).is_none(), "閉じたら貸し出しが消える");
}

/// WAV を、固定の段の WAV と同じに読むが識別子の違う段（`plain-wav-dec/1`。読んだ数を `decodes` に数える）だけで読み、
/// 固定の段の WAV に書くライブラリ（予算 128 MiB：予約枠 64 MiB、作業用のファイルの境は 32 MiB）。遅延のソースで開かないので、直接読めない
/// 形式の長い音声と同じに作業用のファイルの経路を通る（長い値を速く作れる。読み取り側は再現するので、保存はアンカーを作らない）。
fn plain_wav_env(decodes: &Arc<AtomicU64>) -> Env {
    staged_wav_env(decodes, "plain-wav-dec/1", false)
}

/// [`plain_wav_env`] と同じだが、段を再現しない読み取り側（`unreproducible-wav-dec/1`。Platform・External の代わり）と申告する
/// ライブラリ。保存は作業用のファイルをアンカーに昇格する。
fn unreproducible_wav_env(decodes: &Arc<AtomicU64>) -> Env {
    staged_wav_env(decodes, "unreproducible-wav-dec/1", true)
}

/// WAV を識別子 `id` の段（固定の段の WAV と同じに読み、`unreproducible` なら再現しないと申告する）だけで読むライブラリ。
fn staged_wav_env(decodes: &Arc<AtomicU64>, id: &'static str, unreproducible: bool) -> Env {
    let decodes = decodes.clone();
    Env::with(Arc::new(Staged {
        budget: 128 << 20,
        make: Box::new(move || {
            let pinned = CodecSet::pinned();
            let mut set = CodecSet::default();
            let stage = Stage::renamed(pinned_decoder("wav"), id, "wav").counting(&decodes);
            let stage = if unreproducible {
                stage.unreproducible()
            } else {
                stage
            };
            set.add_decoder(Arc::new(stage)).unwrap();
            let probe = Shape::Audio {
                rate: 8_000,
                channels: 1,
                frames: Dim::Exact(1),
            };
            set.add_encoder(pinned.encoder("wav", &probe).unwrap().clone())
                .unwrap();
            set
        }),
    }))
}

/// 作業用のファイルにする長さ（モノラル・f32 で 32 MiB を超える。表示の範囲も全体でなくなるので、エディタの保持量は
/// 予約枠の中に収まり、保存は残りの予算で動ける）。
const LONG: u64 = 129 * C;

/// S24（作業用のファイル）：直接読めない形式の長い音声は作業用のファイルから開き、作業用のファイルの参照ごと照合済みで貸す。
/// 保存は元を読み直さず（デコードが 0）、貸した入力（エディタの作業用のファイルのソース）を通る。結果は貸さないときとバイト単位で
/// 同じ。閉じると貸し出しと作業用のファイルが消える。
#[test]
fn s24_lent_work_file_is_not_decoded_again() {
    let bytes = plain_wav_bytes(8_000, LONG);
    let hash = hash_of(&bytes);

    let decodes = Arc::new(AtomicU64::new(0));
    let env = plain_wav_env(&decodes);
    env.jobs.start().unwrap();
    let id = add_audio(&env.lib, &bytes, "wav");
    let opened = env.open(id);
    let s = opened.session.clone();
    assert!(opened.source.audio.as_ref().unwrap().lazy);
    assert_eq!(
        decodes.load(Ordering::SeqCst),
        1,
        "作業用のファイルを作るのに 1 回読む"
    );
    assert_eq!(env.engine.work_pcm().usage().0, 1);
    let l = lent(&env, id, &hash).expect("作業用のファイルから開いた入力は貸す");
    assert!(l.verified, "作業用のファイルの封の記録は照合済み");
    assert!(l.work.is_some(), "作業用のファイルの参照ごと貸す");
    assert!(matches!(l.anchor, LentAnchor::None));
    assert_eq!(l.decoded.codec, "plain-wav-dec/1");
    drop(l);
    let (input, _) = env.editor(&s).published_input().unwrap();

    env.step(&s, gain(), &Viewport::audio_idle());
    let before = source_stats(&input);
    save_and_wait(&env, &s, None);
    assert_eq!(decodes.load(Ordering::SeqCst), 1, "保存は元を読み直さない");
    let after = source_stats(&input);
    assert!(
        after.reads + after.hits > before.reads + before.hits,
        "保存は貸した入力（作業用のファイルのソース）を通った"
    );
    let got = saved_bytes(&env, id);

    // 貸さないとき：同じ元・同じ編集操作で、貸し出しを引き上げてから保存する
    let other_decodes = Arc::new(AtomicU64::new(0));
    let other = plain_wav_env(&other_decodes);
    other.jobs.start().unwrap();
    let oid = add_audio(&other.lib, &bytes, "wav");
    let o = other.open(oid);
    other.engine.withdraw_input(&o.session);
    let (other_input, _) = other.editor(&o.session).published_input().unwrap();
    other.step(&o.session, gain(), &Viewport::audio_idle());
    let other_before = source_stats(&other_input);
    save_and_wait(&other, &o.session, None);
    let other_after = source_stats(&other_input);
    assert_eq!(
        other_after.reads + other_after.hits,
        other_before.reads + other_before.hits,
        "貸さなければ保存はエディタのソースを通らない"
    );
    assert!(
        got == saved_bytes(&other, oid),
        "貸したときと貸さないときでバイト列が違う"
    );

    // 閉じると貸し出しが消え、作業用のファイルはほかに利用側がなければ消える
    close(&env.engine, &s);
    assert!(lent(&env, id, &hash).is_none());
    assert_eq!(env.engine.work_pcm().usage(), (0, 0));
}

/// 貸すもの・貸さないもの：アンカーから遅延で開いた入力は照合していない（`verified: false`）フラグで、アンカーの記録で貸す。
/// 記録の分からない WAV（事実の行がない）と、丸ごと読んだ入力（短い FLAC）は貸さない。ほかを開くと前の貸し出しは消える。
#[test]
fn only_lazy_inputs_with_a_known_reading_are_lent() {
    let env = Env::new();
    // アンカー
    let bytes = noise_wav(8_000, 2, 2 * C + 9, 61);
    let hash = hash_of(&bytes);
    let id = add_audio(&env.lib, &bytes, "wav");
    let recorded = place_anchor(&env.lib, &bytes, "wav", |d| d.clone());
    let opened = env.open(id);
    assert!(opened.source.audio.as_ref().unwrap().lazy);
    let l = lent(&env, id, &hash).expect("アンカーから遅延で開いた入力は貸す");
    assert!(!l.verified, "アンカーの値は保存が照合する");
    assert!(l.work.is_none());
    assert!(matches!(&l.anchor, LentAnchor::Existing(a) if a.decoded == recorded));
    assert_eq!(l.decoded, recorded);
    drop(l);

    // 記録の分からない WAV：前の貸し出しは消え、新しいものは貸さない
    let plain = noise_wav(8_000, 1, C + 3, 62);
    let pid = add_audio(&env.lib, &plain, "wav");
    let opened = env.open(pid);
    assert!(opened.source.audio.as_ref().unwrap().lazy);
    assert!(
        lent(&env, id, &hash).is_none(),
        "前のエディタの貸し出しは消える"
    );
    assert!(
        lent(&env, pid, &hash_of(&plain)).is_none(),
        "記録の分からない WAV は貸さない"
    );

    // 丸ごと読んだ FLAC
    let value = InputGen::AudioNoise {
        rate: 8_000,
        channels: 1,
        frames: 2 * C,
        seed: 63,
    }
    .generate()
    .unwrap();
    let flac = encode(&value, "flac");
    let fid = add_audio(&env.lib, &flac, "flac");
    let opened = env.open(fid);
    assert!(!opened.source.audio.as_ref().unwrap().lazy);
    assert!(
        lent(&env, fid, &hash_of(&flac)).is_none(),
        "丸ごと読んだ入力は貸さない"
    );
}

/// 保存のときのアンカー（元 `hash`・既定の読み方。なければ None）。
fn anchor_of(env: &Env, hash: &[u8; 32]) -> Option<kura_core::edit::anchors::Anchor> {
    let digest = options_digest(&DecodeOptions::default()).unwrap();
    let hash = *hash;
    env.lib
        .db()
        .read(move |c| kura_core::edit::anchors::find(c, &hash, &digest))
        .unwrap()
}

/// S24（再現しない読み取り側。M13 段 4C の検証後の修正）：Platform・External のように再現しない読み取り側（`unreproducible-wav-dec/1`）で
/// 読む長い音声は作業用のファイルから開き、参照ごと照合済み・アンカーなしで貸す。保存はデコードし直さず、貸した作業用の
/// ファイルをアンカーに昇格する（created。アンカーの内容は作業用のファイルと同じ）。結果は貸さないときとバイト単位で同じ。
/// 開いたまま 2 回目を保存すると、貸し出しは開いたときのまま（アンカーなし）でも同じ記録のアンカーがあるので、昇格をやり直さずに
/// そのアンカーを使う（used）。保存のあとに閉じると、貸し出しと作業用のファイルが消える。
/// （Admit フックを使うホワイトボックス検証は `kura-core` 側 `save_lend_tests` にも保持している。）
#[test]
fn s24_lent_unreproducible_work_file_is_promoted_once() {
    let bytes = plain_wav_bytes(8_000, LONG);
    let hash = hash_of(&bytes);

    let decodes = Arc::new(AtomicU64::new(0));
    let env = unreproducible_wav_env(&decodes);
    env.jobs.start().unwrap();
    let id = add_audio(&env.lib, &bytes, "wav");
    let opened = env.open(id);
    let s = opened.session.clone();
    assert!(opened.source.audio.as_ref().unwrap().lazy);
    assert_eq!(
        decodes.load(Ordering::SeqCst),
        1,
        "作業用のファイルを作るのに 1 回読む"
    );
    let l = lent(&env, id, &hash).expect("作業用のファイルから開いた入力は貸す");
    assert!(l.verified, "作業用のファイルの封の記録は照合済み");
    assert!(matches!(l.anchor, LentAnchor::None));
    assert_eq!(l.decoded.codec, "unreproducible-wav-dec/1");
    assert!(!l.decoded.reproducible, "再現しない読みの記録");
    let work_path = l
        .work
        .as_ref()
        .expect("作業用のファイルの参照ごと貸す")
        .pcm()
        .path
        .clone();
    let decoded = l.decoded.clone();
    drop(l);
    assert!(anchor_of(&env, &hash).is_none());

    // 1 回目：貸した作業用のファイルをアンカーに昇格する
    env.step(&s, gain(), &Viewport::audio_idle());
    let first = save_and_wait(&env, &s, None);
    assert_eq!(first["anchor"], "created", "{first}");
    assert_eq!(decodes.load(Ordering::SeqCst), 1, "保存は元を読み直さない");
    let a = anchor_of(&env, &hash).expect("保存がアンカーを作った");
    assert_eq!(a.decoded, decoded, "アンカーの記録は貸した入力の記録");
    let work = std::fs::read(&work_path).unwrap();
    assert!(
        std::fs::read(env.lib.layout().content_path(&a.hash, &a.ext)).unwrap() == work,
        "アンカーの内容は作業用のファイルと同じ"
    );
    let got = saved_bytes(&env, id);

    // 2 回目（開いたまま）：昇格をやり直さずにアンカーを使う
    env.step(
        &s,
        vec![add(0, "audio.gain", json!({ "db": -2.0 }))],
        &Viewport::audio_idle(),
    );
    let second = save_and_wait(&env, &s, None);
    assert_eq!(
        second["anchor"], "used",
        "2 回目は前の保存が作ったアンカーを使う：{second}"
    );
    assert_eq!(decodes.load(Ordering::SeqCst), 1, "保存は元を読み直さない");

    // 貸さないとき：同じ元・同じ編集操作で、貸し出しを引き上げてから保存する
    let other_decodes = Arc::new(AtomicU64::new(0));
    let other = unreproducible_wav_env(&other_decodes);
    other.jobs.start().unwrap();
    let oid = add_audio(&other.lib, &bytes, "wav");
    let o = other.open(oid);
    other.engine.withdraw_input(&o.session);
    other.step(&o.session, gain(), &Viewport::audio_idle());
    let o1 = save_and_wait(&other, &o.session, None);
    assert_eq!(o1["anchor"], "created", "{o1}");
    assert!(
        got == saved_bytes(&other, oid),
        "貸したときと貸さないときでバイト列が違う"
    );
    assert_eq!(
        anchor_of(&other, &hash).unwrap().hash,
        a.hash,
        "貸さないときも同じアンカー"
    );

    // 閉じると貸し出しが消え、作業用のファイルはほかに利用側がなければ消える
    close(&env.engine, &s);
    assert!(lent(&env, id, &hash).is_none());
    assert_eq!(env.engine.work_pcm().usage(), (0, 0));
}

/// エンコード開始を通知し、解放シグナルまでブロックするテスト用 WAV エンコーダ。
struct GatedWavEncoder {
    inner: Arc<dyn kura_engine::codec::Encoder>,
    entered: Arc<std::sync::mpsc::SyncSender<()>>,
    release: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
}

impl GatedWavEncoder {
    fn wait_gate(&self) {
        let _ = self.entered.try_send(());
        let (lock, cv) = &*self.release;
        let mut ready = lock.lock().unwrap();
        while !*ready {
            ready = cv.wait(ready).unwrap();
        }
    }
}

impl kura_engine::codec::Encoder for GatedWavEncoder {
    fn id(&self) -> &'static str {
        self.inner.id()
    }
    fn tier(&self) -> kura_engine::codec::Tier {
        self.inner.tier()
    }
    fn can_encode(&self, format: &str, shape: &Shape) -> bool {
        self.inner.can_encode(format, shape)
    }
    fn options(&self, format: &str) -> kura_engine::op::ParamSchema {
        self.inner.options(format)
    }
    fn caps(&self, format: &str, opts: &serde_json::Value) -> kura_engine::codec::MetaCaps {
        self.inner.caps(format, opts)
    }
    fn work_bytes(&self, format: &str, shape: &Shape, opts: &serde_json::Value) -> u64 {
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
        self.wait_gate();
        self.inner.encode(value, format, opts, out, mon)
    }
    fn streams(&self, format: &str) -> bool {
        self.inner.streams(format)
    }
    fn stream_passes(&self, format: &str, opts: &serde_json::Value) -> u32 {
        self.inner.stream_passes(format, opts)
    }
    fn stream_work_bytes(&self, format: &str, shape: &Shape, opts: &serde_json::Value) -> u64 {
        self.inner.stream_work_bytes(format, shape, opts)
    }
    fn encode_stream(
        &self,
        src: &mut dyn kura_engine::audio::stream::AudioProducer,
        format: &str,
        opts: &serde_json::Value,
        out: &mut dyn kura_engine::codec::WriteSeek,
        mon: &dyn kura_engine::Monitor,
    ) -> Result<u64, kura_engine::EngineError> {
        self.wait_gate();
        self.inner.encode_stream(src, format, opts, out, mon)
    }
}

/// S24（保存中の実エディタ終了回帰）: 作業用 PCM を貸し出した音声保存の実行中に実エディタを `close()` しても、
/// 貸し出しは即座に引き上げられつつ、保存が保持している `WorkPcm` 参照により作業ファイルは保存完了まで生存し、
/// 保存はデコードし直さず完了して完了後に作業ファイルが回収されること。
#[test]
fn s24_close_during_active_save_withdraws_lent_input_while_work_file_survives() {
    let bytes = plain_wav_bytes(8_000, LONG);
    let hash = hash_of(&bytes);

    let decodes = Arc::new(AtomicU64::new(0));
    let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
    let release = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let decodes_c = Arc::clone(&decodes);
    let tx_c = Arc::new(tx);
    let release_c = Arc::clone(&release);

    let env = Env::with(Arc::new(Staged {
        budget: 128 << 20,
        make: Box::new(move || {
            let pinned = CodecSet::pinned();
            let mut set = CodecSet::default();
            let stage = Stage::renamed(pinned_decoder("wav"), "unreproducible-wav-dec/1", "wav")
                .counting(&decodes_c)
                .unreproducible();
            set.add_decoder(Arc::new(stage)).unwrap();
            let probe = Shape::Audio {
                rate: 8_000,
                channels: 1,
                frames: Dim::Exact(1),
            };
            let inner = pinned.encoder("wav", &probe).unwrap().clone();
            set.add_encoder(Arc::new(GatedWavEncoder {
                inner,
                entered: Arc::clone(&tx_c),
                release: Arc::clone(&release_c),
            }))
            .unwrap();
            set
        }),
    }));
    env.jobs.start().unwrap();

    let id = add_audio(&env.lib, &bytes, "wav");
    let opened = env.open(id);
    let s = opened.session.clone();
    let work_path = lent(&env, id, &hash)
        .expect("作業用のファイルを貸していること")
        .work
        .expect("作業用のファイル参照")
        .pcm()
        .path
        .clone();
    assert!(work_path.is_file());

    env.step(&s, gain(), &Viewport::audio_idle());
    let job = save(&env.env(), &s, SaveMode::Overwrite, None).unwrap().job;

    // 保存がエンコード段階（貸出借用後）に入るまで待つ
    rx.recv_timeout(Duration::from_secs(30))
        .expect("保存エンコーダが開始しませんでした");

    // 保存実行中に実エディタを閉じる
    close(&env.engine, &s);
    assert!(
        lent(&env, id, &hash).is_none(),
        "エディタ終了で貸し出しは即座に引き上げられる"
    );
    assert!(
        work_path.is_file(),
        "保存が WorkPcm 参照を保持している間は作業用ファイルが生存する"
    );
    assert_eq!(env.engine.work_pcm().usage().0, 1);

    // エンコーダを解放して保存完了を待つ
    {
        let (lock, cv) = &*release;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    assert!(env.jobs.wait_idle(WAIT));
    let record = env.jobs.get(job).unwrap();
    assert_eq!(record.state, JobState::Done, "{:?}", record.message);
    assert_eq!(decodes.load(Ordering::SeqCst), 1, "元を再デコードしない");
    assert_eq!(
        env.engine.work_pcm().usage(),
        (0, 0),
        "保存完了後に作業用ファイルが回収される"
    );
}
