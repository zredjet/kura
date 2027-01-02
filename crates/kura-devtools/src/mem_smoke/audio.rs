//! M13 / M17 / M18 音声（60 分の 1 操作・解析・保存・エディタ）のメモリ煙テスト。

use std::collections::BTreeMap;
use std::path::Path;

use kura_engine::codec::CodecSet;
use kura_engine::doc::{DecodeOptions, InputId, OutputId};
use kura_engine::render::Engine;
use kura_engine::render::estimate::{EstimateSpec, Sink, Source};
use kura_engine::testgen::InputGen;
use kura_engine::{Digest, Graph, NoMonitor, Value};
use kura_test_support::testing::single_node_graph;
use serde_json::json;

use super::harness::*;

// ---- M13 段 1：60 分の音声の 1 操作（合成のソース） ----

/// 子プロセスに渡す音声のケース。
pub(super) const AUDIO_CASE: &str = "audio-60min-step";
/// 音声の長さ（秒）とソースの LRU の上限。
pub(super) const AUDIO_SECONDS: u64 = 60 * 60;
pub(super) const AUDIO_RATE: u64 = 48_000;
pub(super) const AUDIO_LRU: u64 = 64 * MIB;

/// trim → fade → normalize → gain → set_loop（kura-engine の tests/long_audio.rs と同じ形）。
pub(super) fn audio_document(frames: u64, db: f64) -> Graph {
    let r = AUDIO_RATE;
    let mut g = single_node_graph(
        "audio.trim",
        1,
        json!({ "start": r + 123, "end": frames - r }),
    )
    .unwrap();
    g.push_linear(
        "audio.fade",
        1,
        json!({ "fadeIn": 2 * r, "fadeOut": 3 * r, "curve": "equalPower" }),
        2,
    )
    .unwrap();
    g.push_linear(
        "audio.normalize",
        1,
        json!({ "target": -16.0, "peakLimit": -1.0 }),
        3,
    )
    .unwrap();
    g.push_linear("audio.gain", 1, json!({ "db": db }), 4)
        .unwrap();
    g.push_linear(
        "audio.set_loop",
        1,
        json!({ "loop": { "start": 10 * r, "end": 20 * r } }),
        5,
    )
    .unwrap();
    g
}

/// 音声の 1 操作の通し：60 分・48 kHz ステレオの合成のソース（LRU 64 MiB）を遅延の入力にして、見えている 10 秒 ＋ 試聴の 6 秒を
/// 表示し（最初の表示で normalize の計測をストリーミングで解く）、ゲインの引数の 1 操作を表示する。返すのは（最初の表示の見積もりの
/// ピーク, 1 操作の見積もりのピーク, 1 操作でソースが作ったチャンクの数）。
pub(super) fn audio_flow() -> (u64, u64, u64) {
    use kura_engine::render::cache::{Fingerprint, FingerprintedInput, NodeCache};
    use kura_engine::render::estimate::CacheProbe;
    use kura_engine::render::region::Area;
    use kura_engine::render::view::ViewRequest;
    use kura_engine::value::{Audio, AudioMeta};
    use kura_test_support::testing::source::SyntheticSource;
    use std::sync::Arc;
    let frames = AUDIO_SECONDS * AUDIO_RATE;
    let engine = Engine::new().unwrap();
    let src = Arc::new(SyntheticSource::new(
        AUDIO_RATE as u32,
        2,
        frames,
        7,
        AUDIO_LRU,
    ));
    let value = Value::Audio(Arc::new(
        Audio::from_source(src.clone(), AudioMeta::default()).unwrap(),
    ));
    let shapes = BTreeMap::from([(InputId(0), value.shape())]);
    let inputs = BTreeMap::from([(
        InputId(0),
        FingerprintedInput {
            value,
            source: Digest([1; 32]),
            fingerprint: Fingerprint(Digest([2; 32])),
        },
    )]);
    let (at, audition) = (frames / 3, frames / 2);
    let area = Area::span(at, at + 10 * AUDIO_RATE)
        .union(&Area::span(audition, audition + 6 * AUDIO_RATE));
    let req = ViewRequest {
        output: OutputId(0),
        area: area.clone(),
        focus: None,
    };
    let mut cache = NodeCache::new(512 * MIB);
    cache.register_external(&inputs[&InputId(0)].value);
    let spec = |plan: &kura_engine::render::Plan| {
        EstimateSpec::new(TASKS as u64)
            .all_inputs(plan, Source::Held)
            .area(OutputId(0), area.clone())
    };
    let first_plan = engine
        .compile(&audio_document(frames, -2.0), &shapes)
        .unwrap();
    let first_est = engine
        .estimate(
            &first_plan,
            &spec(&first_plan),
            Some(CacheProbe {
                cache: &cache,
                inputs: &inputs,
            }),
        )
        .unwrap();
    let first = engine
        .render_view(&first_plan, &inputs, &mut cache, &req, None, &NoMonitor)
        .unwrap();
    let plan = engine
        .compile(&audio_document(frames, -5.0), &shapes)
        .unwrap();
    let step_est = engine
        .estimate(
            &plan,
            &spec(&plan),
            Some(CacheProbe {
                cache: &cache,
                inputs: &inputs,
            }),
        )
        .unwrap();
    let before = kura_engine::audio::source::AudioSource::stats(src.as_ref()).reads;
    let got = engine
        .render_view(
            &plan,
            &inputs,
            &mut cache,
            &req,
            Some(&first.view),
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(got.area.presolved, 0);
    let reads = kura_engine::audio::source::AudioSource::stats(src.as_ref()).reads - before;
    (first_est.peak, step_est.peak, reads)
}

/// 子プロセス（音声の 1 操作）：`base` は何も作らない、`run` は通しを回す。
pub(super) fn audio_child() {
    let Ok(spec) = std::env::var(CASE_ENV) else {
        return;
    };
    let Some((name, stage)) = spec.split_once(':') else {
        return;
    };
    if name != AUDIO_CASE || stage == "base" {
        return;
    }
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(TASKS)
        .build()
        .unwrap();
    pool.install(audio_flow);
}

// ---- M13 段 2：60 分の音声の解析（ストリーミングで解く） ----

/// 子プロセスに渡す解析のケース。
pub(super) const ANALYZE_CASE: &str = "audio-60min-analyze";
/// 解析の N（ストリーミングで解くので長さによらない数十 MB。窓 2 つ（16 MiB）・結果・ダイジェスト・読みのチャンクに余裕を見る）。
pub(super) const ANALYZE_N: u64 = 96 * MIB;

/// 60 分・48 kHz ステレオの 16 ビットの WAV を `path` に書く（サンプルは位置から決める雑音と正弦。値は丸ごと作らない）。
pub(super) fn write_long_wav(path: &Path) {
    use std::io::Write;
    let frames = AUDIO_SECONDS * AUDIO_RATE;
    let data = frames * 2 * 2;
    let mut f = std::io::BufWriter::with_capacity(4 << 20, std::fs::File::create(path).unwrap());
    let mut head = Vec::new();
    head.extend_from_slice(b"RIFF");
    head.extend_from_slice(&((36 + data) as u32).to_le_bytes());
    head.extend_from_slice(b"WAVEfmt ");
    head.extend_from_slice(&16u32.to_le_bytes());
    head.extend_from_slice(&1u16.to_le_bytes());
    head.extend_from_slice(&2u16.to_le_bytes());
    head.extend_from_slice(&(AUDIO_RATE as u32).to_le_bytes());
    head.extend_from_slice(&((AUDIO_RATE * 4) as u32).to_le_bytes());
    head.extend_from_slice(&4u16.to_le_bytes());
    head.extend_from_slice(&16u16.to_le_bytes());
    head.extend_from_slice(b"data");
    head.extend_from_slice(&(data as u32).to_le_bytes());
    f.write_all(&head).unwrap();
    let mut x: u32 = 0x9e37_79b9;
    let mut buf = Vec::with_capacity(1 << 20);
    for i in 0..frames {
        for c in 0..2u32 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            // ゆっくり大きさの変わる雑音（ゲートを通るブロックと通らないブロックを混ぜる）
            let level = ((i / AUDIO_RATE) % 40) as i32 * 300 + c as i32 * 50;
            let s = ((x >> 16) as i32 - 32_768) * level / 12_000;
            buf.extend_from_slice(&(s.clamp(-32_768, 32_767) as i16).to_le_bytes());
        }
        if buf.len() >= 1 << 20 {
            f.write_all(&buf).unwrap();
            buf.clear();
        }
    }
    f.write_all(&buf).unwrap();
    f.flush().unwrap();
}

/// 子プロセスに渡す入力の形式（解析のケース）。
pub(super) const FORMAT_ENV: &str = "KURA_MEM_SMOKE_FORMAT";
/// 埋め込みの画像を持つ音声の解析のケース（M13 段 2 の検証後の修正）。
pub(super) const HELD_CASES: [&str; 2] = ["audio-flac-pictures-analyze", "audio-m4a-covr-analyze"];

/// 解析のジョブと同じ段で形を読む（段の順に試し、読めた段を返す）。
pub(super) fn staged_shape(
    codecs: &CodecSet,
    engine: &Engine,
    path: &Path,
    format: &str,
) -> (kura_engine::Shape, kura_engine::codec::PickedStage) {
    codecs
        .shape_path_staged(
            path,
            format,
            &DecodeOptions::default(),
            engine.limits(),
            &NoMonitor,
            None,
            &mut |_| Ok(()),
        )
        .unwrap()
}

/// 解析のジョブの見積もり（実際に読む段の `stage_stream_work_bytes` で数えた `estimate_stream` と、その段で形の読み取りに必要な量の
/// 大きい方。`Run::solve_stream` と同じ）。
pub(super) fn analyze_estimate(path: &Path, format: &str) -> u64 {
    let codecs = CodecSet::pinned();
    let engine = Engine::new().unwrap();
    let (shape, stage) = staged_shape(&codecs, &engine, path, format);
    let len = std::fs::metadata(path).unwrap().len();
    let reqs = kura_core::analysis::plan::stream_requests(&shape);
    kura_core::analysis::job::estimate_stream(
        codecs.stage_stream_work_bytes(&stage, format, &shape, len),
        engine.analyses(),
        &shape,
        &reqs,
        TASKS as u64,
    )
    .max(stage.shape_bytes)
}

/// 解析の通し：ファイルを解析のジョブと同じ段でストリーミングで読み、同じ要求（`stream_requests`）をファンアウトにストリーミングで解く。返すのは結果の
/// 数。
pub(super) fn analyze_flow(path: &Path, format: &str) -> usize {
    let engine = Engine::new().unwrap();
    let codecs = CodecSet::pinned();
    let opts = DecodeOptions::default();
    let (shape, stage) = staged_shape(&codecs, &engine, path, format);
    let reqs = kura_core::analysis::plan::stream_requests(&shape);
    let mut fan = engine.analyze_stream(&reqs, &shape);
    codecs
        .decode_stream_with_path(
            stage.id,
            path,
            format,
            &opts,
            engine.limits(),
            &mut fan,
            &NoMonitor,
        )
        .unwrap();
    let got = fan.finish(&NoMonitor);
    assert!(
        got.iter().all(Result::is_ok),
        "{:?}",
        got.iter().map(|r| r.as_ref().err()).collect::<Vec<_>>()
    );
    got.len()
}

/// 子プロセス（音声の解析）：`base` は何も作らない、`run` は通しを回す。
pub(super) fn analyze_child() {
    let Ok(spec) = std::env::var(CASE_ENV) else {
        return;
    };
    let Some((name, stage)) = spec.split_once(':') else {
        return;
    };
    if !(name == ANALYZE_CASE || HELD_CASES.contains(&name)) || stage == "base" {
        return;
    }
    let path = std::path::PathBuf::from(std::env::var(FILE_ENV).unwrap());
    let format = std::env::var(FORMAT_ENV).unwrap_or_else(|_| "wav".into());
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(TASKS)
        .build()
        .unwrap();
    let t = std::time::Instant::now();
    let n = pool.install(|| analyze_flow(&path, &format));
    eprintln!("{name}: 結果 {n} 個・{:.2} 秒", t.elapsed().as_secs_f64());
}

/// 解析の子プロセスを `base`・`run` で起こし、(ピークから基準を引いた量, 基準, `run` の標準エラー)。`/usr/bin/time -l` が
/// 使えなければ None。
pub(super) fn analyze_peak(name: &str, path: &Path, format: &str) -> Option<(u64, u64, String)> {
    let exe = std::env::current_exe().unwrap();
    let run = |stage: &str| -> Option<(u64, String)> {
        let out = time_l()
            .arg(&exe)
            .args([
                "--exact",
                "mem_smoke::tests::analyze_child",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
                "-q",
            ])
            .env(CASE_ENV, format!("{name}:{stage}"))
            .env(FILE_ENV, path)
            .env(FORMAT_ENV, format)
            .output()
            .ok()?;
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        let footprint = stderr
            .lines()
            .find(|l| l.contains("peak memory footprint"))
            .and_then(|l| l.split_whitespace().next())
            .and_then(|n| n.parse().ok())?;
        assert!(out.status.success(), "{stage}: {stderr}");
        Some((footprint, stderr))
    };
    let (base, _) = run("base")?;
    let (peak, log) = run("run")?;
    Some((peak.saturating_sub(base), base, log))
}

/// M13 段 2（D12）：60 分・48 kHz ステレオの 16 ビットの WAV をストリーミングで解析する子プロセスのピークから基準を引いた量が、
/// N（96 MiB）以下で、解析のジョブの見積もり（`estimate_stream`）× 1.25 ＋ 4 MiB 以下。値（1.38 GB）を持たない。
/// 重い（691 MB のファイルを書く）ので、ふだんは回さない：
/// `cargo test --release -p kura-devtools mem_smoke::tests::audio_60min_analyze -- --ignored --nocapture`。
pub(super) fn audio_60min_analyze_stays_within_n() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("long.wav");
    let t = std::time::Instant::now();
    write_long_wav(&path);
    eprintln!(
        "{ANALYZE_CASE}: WAV を書いた（{:.1} 秒）",
        t.elapsed().as_secs_f64()
    );
    let est = analyze_estimate(&path, "wav");
    let Some((used, base, log)) = analyze_peak(ANALYZE_CASE, &path, "wav") else {
        eprintln!("/usr/bin/time -l が使えないので、音声の解析のメモリの煙のテストを見送ります");
        return;
    };
    let took = log
        .lines()
        .find(|l| l.starts_with(ANALYZE_CASE))
        .unwrap_or_default()
        .to_string();
    eprintln!(
        "{ANALYZE_CASE}: 通し {:.1} MiB（N {:.1}・見積もり {:.1}）・基準 {:.1} MiB・値なら {:.1} MiB・{took}",
        mib(used),
        mib(ANALYZE_N),
        mib(est),
        mib(base),
        mib(AUDIO_SECONDS * AUDIO_RATE * 2 * 4),
    );
    assert!(
        used <= ANALYZE_N,
        "{ANALYZE_CASE}: 実測 {used} バイト > N {ANALYZE_N}"
    );
    assert!(
        used <= bound(est),
        "{ANALYZE_CASE}: 実測 {used} バイト > 見積もり {est} × 1.25 ＋ 4 MiB"
    );
}

/// 2 秒・44.1 kHz ステレオの FLAC の STREAMINFO の後ろに、PICTURE（各 `size` バイトの画像）を `n` 個差し込む。
pub(super) fn flac_with_pictures(n: usize, size: usize) -> Vec<u8> {
    let v = InputGen::AudioNoise {
        rate: 44_100,
        channels: 2,
        frames: 88_200,
        seed: 7,
    }
    .generate()
    .unwrap();
    let bytes = CodecSet::pinned()
        .encode_bytes(&v, "flac", &json!({ "bits": 16 }), &NoMonitor)
        .unwrap()
        .0;
    let at = 4 + 4 + 34;
    let mut f = bytes[..at].to_vec();
    let was_last = f[4] & 0x80 != 0;
    f[4] &= 0x7f;
    for i in 0..n {
        let mut body = 3u32.to_be_bytes().to_vec();
        body.extend_from_slice(&9u32.to_be_bytes());
        body.extend_from_slice(b"image/png");
        body.extend_from_slice(&[0u8; 20]);
        body.extend_from_slice(&u32::try_from(size).unwrap().to_be_bytes());
        body.resize(body.len() + size, 0x11);
        f.push(6 | if was_last && i + 1 == n { 0x80 } else { 0 });
        f.extend_from_slice(&u32::try_from(body.len()).unwrap().to_be_bytes()[1..]);
        f.extend_from_slice(&body);
    }
    f.extend_from_slice(&bytes[at..]);
    f
}

/// ffmpeg の AAC の m4a（フィクスチャ。moov が最後）の moov の後ろに、`size` バイトの covr を持つ udta/meta/ilst を足す。
pub(super) fn m4a_with_covr(size: usize) -> Vec<u8> {
    let b = std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../kura-engine/fixtures/aac-lc-ffmpeg.m4a"),
    )
    .unwrap();
    let atom = |kind: &[u8; 4], body: &[u8]| {
        let mut o = u32::try_from(8 + body.len())
            .unwrap()
            .to_be_bytes()
            .to_vec();
        o.extend_from_slice(kind);
        o.extend_from_slice(body);
        o
    };
    let mut data = 14u32.to_be_bytes().to_vec();
    data.extend_from_slice(&[0; 4]);
    data.resize(data.len() + size, 0x55);
    let ilst = atom(b"ilst", &atom(b"covr", &atom(b"data", &data)));
    let mut hdlr = vec![0u8; 8];
    hdlr.extend_from_slice(b"mdirappl");
    hdlr.extend_from_slice(&[0u8; 9]);
    let mut meta = vec![0u8; 4];
    meta.extend_from_slice(&atom(b"hdlr", &hdlr));
    meta.extend_from_slice(&ilst);
    let udta = atom(b"udta", &atom(b"meta", &meta));
    let mut at = 0usize;
    let mut moov = None;
    while at + 8 <= b.len() {
        let s = u32::from_be_bytes(b[at..at + 4].try_into().unwrap()) as usize;
        if &b[at + 4..at + 8] == b"moov" {
            moov = Some((at, s));
        }
        at += s;
    }
    let (m, ms) = moov.unwrap();
    assert_eq!(m + ms, b.len(), "moov が最後でない");
    let mut f = b.clone();
    f[m..m + 4].copy_from_slice(&u32::try_from(ms + udta.len()).unwrap().to_be_bytes());
    f.extend_from_slice(&udta);
    f
}

/// M13 段 2 の検証後の修正：大きな画像を埋め込んだ FLAC（15 MiB の PICTURE が 3 つ）と m4a（30 MiB の covr）を流して
/// 解析する子プロセスのピークから基準を引いた量が、解析のジョブの見積もり × 1.25 ＋ 4 MiB 以下（読み取り側が持ち続ける画像を
/// 数える。前の見積もりは内容によらない定数で、FLAC は 9.4 MiB に対してピーク 46.5 MiB だった）。M16 段 1 の自作の FLAC の
/// 読み取り側は PICTURE を読み飛ばすので、FLAC の見積もりは画像を数えず、実測も画像の部分を持たないことをこの上限で確認する。
/// m4a も M16 段 4 から自作の MP4 のリーダー（AAC）で読み、covr を読み飛ばすので同じ（前の symphonia のリーダーは covr を持った）。
pub(super) fn held_pictures_analyze_within_estimate() {
    let dir = tempfile::tempdir().unwrap();
    for (name, format, bytes) in [
        (HELD_CASES[0], "flac", flac_with_pictures(3, 15 << 20)),
        (HELD_CASES[1], "m4a", m4a_with_covr(30 << 20)),
    ] {
        let path = dir.path().join(format!("{name}.{format}"));
        std::fs::write(&path, &bytes).unwrap();
        let est = analyze_estimate(&path, format);
        // どちらの見積もりも画像を数えない（自作の読み取り側は画像を持たない）
        assert!(est < (bytes.len() as u64), "{name}: 見積もり {est}");
        let Some((used, base, _)) = analyze_peak(name, &path, format) else {
            eprintln!("/usr/bin/time -l が使えないので、{name} のメモリの煙のテストを見送ります");
            return;
        };
        eprintln!(
            "{name}: 通し {:.1} MiB（見積もり {:.1}・ファイル {:.1}）・基準 {:.1} MiB",
            mib(used),
            mib(est),
            mib(bytes.len() as u64),
            mib(base)
        );
        assert!(
            used <= bound(est),
            "{name}: 実測 {used} バイト > 見積もり {est} × 1.25 ＋ 4 MiB"
        );
    }
}
/// 子プロセスのピーク（テスト `test` を、ケース `spec` で起こす）。`/usr/bin/time -l` が使えなければ None。
pub(super) fn peak_of(test: &str, spec: &str) -> Option<u64> {
    let exe = std::env::current_exe().unwrap();
    let out = time_l()
        .arg(exe)
        .args([
            "--exact",
            test,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
            "-q",
        ])
        .env(CASE_ENV, spec)
        .output()
        .ok()?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    let footprint = stderr
        .lines()
        .find(|l| l.contains("peak memory footprint"))
        .and_then(|l| l.split_whitespace().next())
        .and_then(|n| n.parse().ok())?;
    assert!(out.status.success(), "{spec}: {stderr}");
    Some(footprint)
}

/// M13 段 1（E41 の実測）：60 分の音声の 1 操作の子プロセスのピーク（ストリーミング求解を含む最初の表示 ＋ 1 操作）から基準を引いた量が、
/// N（ソースの LRU の上限 ＋ 64 MiB）以下で、見積もり（範囲の描画の見積もりのピーク ＋ キャッシュが数えるソースの LRU）× 1.25 ＋
/// 4 MiB 以下。重い（デバッグのビルドで数十秒を 2 回）ので、ふだんは回さない：
/// `cargo test --release -p kura-devtools mem_smoke::tests::audio_60min_step -- --ignored --nocapture`。
pub(super) fn audio_60min_step_stays_within_n() {
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(TASKS)
        .build()
        .unwrap();
    let (first_est, step_est, reads) = pool.install(audio_flow);
    let test = "mem_smoke::tests::audio_child";
    let (Some(base), Some(run)) = (
        peak_of(test, &format!("{AUDIO_CASE}:base")),
        peak_of(test, &format!("{AUDIO_CASE}:run")),
    ) else {
        eprintln!("/usr/bin/time -l が使えないので、音声のメモリの煙のテストを見送ります");
        return;
    };
    let used = run.saturating_sub(base);
    let n = AUDIO_LRU + 64 * MIB;
    let est = first_est.max(step_est);
    eprintln!(
        "{AUDIO_CASE}: 通し {:.1} MiB（N {:.1}・見積もり 最初の表示 {:.1}／1 操作 {:.1} ＋ ソースの LRU {:.1}）・1 操作でソースが作った\
         チャンク {reads}・基準 {:.1} MiB",
        mib(used),
        mib(n),
        mib(first_est),
        mib(step_est),
        mib(AUDIO_LRU),
        mib(base),
    );
    assert!(used <= n, "{AUDIO_CASE}: 実測 {used} バイト > N {n}");
    assert!(
        used <= bound(est + AUDIO_LRU),
        "{AUDIO_CASE}: 実測 {used} バイト > 見積もり {} × 1.25 ＋ 4 MiB",
        est + AUDIO_LRU
    );
}

// ---- M13 段 3：60 分の音声の保存（ストリーミングで書く） ----

/// 子プロセスに渡す保存のケース。
pub(super) const SAVE_CASE: &str = "audio-60min-save";
/// 保存の N（ソースの LRU の上限 ＋ 128 MiB。窓・エンコーダのストリームの作業領域・ダイジェスト・ストリーミング求解の結果）。音声のチャンク
/// （1 チャンネル 256 KiB）を libmalloc が抱える部分は、アプリと同じ設定（`MallocSpaceEfficient`。[`time_l`]）で返るので数えない
/// （M13 段 7。設定なしでは FLAC 163・ogg 196・WAV 158 MiB、ありでは 25.5・34.5・25.4 MiB。ADR-183）。
pub(super) const SAVE_N: u64 = AUDIO_LRU + 128 * MIB;

/// 子プロセスに渡すイコライザの位相（`minimum`・`linear`。なければイコライザなし。M17 段 9）。
pub(super) const EQ_ENV: &str = "KURA_MEM_SMOKE_EQ";

/// 保存の文書：イコライザなしは [`audio_document`]、ありは正規化の前に 8 段のイコライザ（`phase`）を挟んだもの（bench edit の
/// NFR-22 と同じ文書）。
pub(super) fn save_graph(frames: u64, eq: Option<&str>) -> Graph {
    match eq {
        None => audio_document(frames, -2.0),
        Some(phase) => {
            crate::bench_edit::eq::save_document(AUDIO_RATE as u32, frames, Some(phase)).unwrap()
        }
    }
}

/// 保存の見積もり（60 分の合成のソースを遅延の入力に、trim → fade → （イコライザ）→ normalize → gain → set_loop を `format` に
/// ストリーミングで書く）。
pub(super) fn save_estimate(format: &str, opts: &serde_json::Value, eq: Option<&str>) -> u64 {
    let frames = AUDIO_SECONDS * AUDIO_RATE;
    let engine = Engine::new().unwrap();
    let codecs = CodecSet::pinned();
    let shape = kura_engine::Shape::Audio {
        rate: AUDIO_RATE as u32,
        channels: 2,
        frames: kura_engine::Dim::Exact(frames),
    };
    let plan = engine
        .compile(
            &save_graph(frames, eq),
            &BTreeMap::from([(InputId(0), shape)]),
        )
        .unwrap();
    let spec = EstimateSpec::new(TASKS as u64)
        .stream(OutputId(0))
        .digests(true)
        .input(
            InputId(0),
            Source::Lazy {
                resident: AUDIO_LRU,
            },
        )
        .output(
            OutputId(0),
            Sink::Encode {
                codecs: &codecs,
                format,
                opts,
            },
        );
    engine.estimate(&plan, &spec, None).unwrap().peak
}

/// 保存の通し：60 分・48 kHz ステレオの合成のソース（LRU 64 MiB）を遅延の入力にして、計画の出力を `format` にストリーミングで書く
/// （書き先は一時のファイル）。返すのは書いたバイト数。
pub(super) fn save_flow(
    format: &str,
    opts: &serde_json::Value,
    eq: Option<&str>,
    out: &Path,
) -> u64 {
    use kura_engine::render::cache::{Fingerprint, FingerprintedInput, NodeCache};
    use kura_engine::value::{Audio, AudioMeta};
    use kura_test_support::testing::source::SyntheticSource;
    use std::sync::Arc;
    let frames = AUDIO_SECONDS * AUDIO_RATE;
    let engine = Engine::new().unwrap();
    let codecs = CodecSet::pinned();
    let src = Arc::new(SyntheticSource::new(
        AUDIO_RATE as u32,
        2,
        frames,
        7,
        AUDIO_LRU,
    ));
    let value = Value::Audio(Arc::new(
        Audio::from_source(src, AudioMeta::default()).unwrap(),
    ));
    let shapes = BTreeMap::from([(InputId(0), value.shape())]);
    let inputs = BTreeMap::from([(
        InputId(0),
        FingerprintedInput {
            value,
            source: Digest([1; 32]),
            fingerprint: Fingerprint(Digest([2; 32])),
        },
    )]);
    let plan = engine.compile(&save_graph(frames, eq), &shapes).unwrap();
    let mut cache = NodeCache::new(0);
    let mut stream = engine
        .output_stream(&plan, &inputs, &mut cache, OutputId(0), &NoMonitor)
        .unwrap();
    let mut file = std::io::BufWriter::new(std::fs::File::create(out).unwrap());
    let se = codecs
        .encode_stream(&mut stream, format, opts, &mut file, &NoMonitor)
        .unwrap();
    use std::io::Write;
    file.flush().unwrap();
    se.bytes
}

pub(super) fn save_opts(format: &str) -> serde_json::Value {
    match format {
        "ogg" => json!({ "quality": 5 }),
        _ => json!({}),
    }
}

/// 子プロセス（音声の保存）：`base` は何も作らない、`run` は通しを回す。
pub(super) fn save_child() {
    let Ok(spec) = std::env::var(CASE_ENV) else {
        return;
    };
    let Some((name, stage)) = spec.split_once(':') else {
        return;
    };
    if name != SAVE_CASE || stage == "base" {
        return;
    }
    let path = std::path::PathBuf::from(std::env::var(FILE_ENV).unwrap());
    let format = std::env::var(FORMAT_ENV).unwrap_or_else(|_| "flac".into());
    let eq = std::env::var(EQ_ENV).ok();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(TASKS)
        .build()
        .unwrap();
    let t = std::time::Instant::now();
    let n = pool.install(|| save_flow(&format, &save_opts(&format), eq.as_deref(), &path));
    eprintln!(
        "{name}・{format}・イコライザ {}: {n} バイト・{:.2} 秒",
        eq.as_deref().unwrap_or("なし"),
        t.elapsed().as_secs_f64()
    );
}

/// 保存の子プロセスを基準と通しの 2 回起動し、ピークの差を N と見積もりに照合して、外れたら `failed` に足す。
/// `/usr/bin/time -l` が使えなければ false。
pub(super) fn check_save(
    dir: &Path,
    format: &str,
    eq: Option<&str>,
    failed: &mut Vec<String>,
) -> bool {
    let est = save_estimate(format, &save_opts(format), eq);
    let tag = eq.map_or_else(
        || format.to_string(),
        |p| format!("{format}・イコライザ {p}"),
    );
    let path = dir.join(format!("out.{format}"));
    let exe = std::env::current_exe().unwrap();
    let run = |stage: &str| -> Option<(u64, String)> {
        let mut cmd = time_l();
        cmd.arg(&exe)
            .args([
                "--exact",
                "mem_smoke::tests::save_child",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
                "-q",
            ])
            .env(CASE_ENV, format!("{SAVE_CASE}:{stage}"))
            .env(FILE_ENV, &path)
            .env(FORMAT_ENV, format);
        match eq {
            Some(p) => cmd.env(EQ_ENV, p),
            // 親の環境に残っていても、イコライザなしのケースの子に漏らさない
            None => cmd.env_remove(EQ_ENV),
        };
        let out = cmd.output().ok()?;
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        let footprint = stderr
            .lines()
            .find(|l| l.contains("peak memory footprint"))
            .and_then(|l| l.split_whitespace().next())
            .and_then(|n| n.parse().ok())?;
        assert!(out.status.success(), "{stage}: {stderr}");
        Some((footprint, stderr))
    };
    let (Some((base, _)), Some((peak, log))) = (run("base"), run("run")) else {
        eprintln!("/usr/bin/time -l が使えないので、保存のメモリの煙のテストを見送ります");
        return false;
    };
    let used = peak.saturating_sub(base);
    let line = log
        .lines()
        .find(|l| l.contains(SAVE_CASE))
        .unwrap_or("")
        .to_string();
    eprintln!(
        "{SAVE_CASE}・{tag}: 通し {:.1} MiB（N {:.1}・見積もり {:.1}）・基準 {:.1} MiB・{line}",
        mib(used),
        mib(SAVE_N),
        mib(est),
        mib(base),
    );
    if used > SAVE_N {
        failed.push(format!("{tag}: 実測 {used} バイト > N {SAVE_N}"));
    }
    if used > bound(est) {
        failed.push(format!(
            "{tag}: 実測 {used} バイト > 見積もり {est} × 1.25 ＋ 4 MiB"
        ));
    }
    true
}

/// M13 段 3（E7）：60 分・48 kHz ステレオの合成のソースを FLAC・ogg q5 にストリーミングで書く子プロセスのピークから基準を引いた量が、
/// N（ソースの LRU ＋ 128 MiB）以下で、保存の見積もり（`EstimateSpec::stream`）× 1.25 ＋ 4 MiB 以下。値（1.38 GB）も書いた
/// バイト列も持たない。重いので、ふだんは回さない：
/// `cargo test --release -p kura-devtools mem_smoke::tests::audio_60min_save -- --ignored --nocapture`。
pub(super) fn audio_60min_save_stays_within_n() {
    let dir = tempfile::tempdir().unwrap();
    let mut failed: Vec<String> = Vec::new();
    for format in ["flac", "ogg", "wav"] {
        if !check_save(dir.path(), format, None, &mut failed) {
            return;
        }
    }
    assert!(failed.is_empty(), "{failed:?}");
}

/// M17 段 9（NFR-22 の通しのメモリ）：60 分・48 kHz ステレオの合成のソースを、正規化の前に 8 段のイコライザ（最小位相・直線位相）を
/// 挟んで FLAC にストリーミングで書く子プロセスのピークから基準を引いた量が、N（ソースの LRU ＋ 128 MiB）以下で、保存の見積もり × 1.25 ＋
/// 4 MiB 以下。最小位相は状態の表（区切りの状態）を、直線位相は FFT の作業列と H を持つ。重いので、ふだんは回さない：
/// `cargo test --release -p kura-devtools mem_smoke::tests::audio_60min_eq_save -- --ignored --nocapture`。
pub(super) fn audio_60min_eq_save_stays_within_n() {
    let dir = tempfile::tempdir().unwrap();
    let mut failed: Vec<String> = Vec::new();
    for phase in ["minimum", "linear"] {
        if !check_save(dir.path(), "flac", Some(phase), &mut failed) {
            return;
        }
    }
    assert!(failed.is_empty(), "{failed:?}");
}

// ---- M34b：60 分のシームレスループクロスフェード保存（ストリーミングで書く） ----

pub(super) const LOOP_XFADE_CASE: &str = "audio-60min-loop-crossfade";
pub(super) const LOOP_XFADE_DONE_MARK: &str = "audio-60min-loop-crossfade:verified";

fn loop_crossfade_graph() -> Graph {
    let r = AUDIO_RATE;
    single_node_graph(
        "audio.loop_crossfade",
        1,
        json!({
            "loop": { "start": 5 * 60 * r, "end": 55 * 60 * r },
            "fadeMs": 500.0,
            "curve": "equalPower"
        }),
    )
    .unwrap()
}

fn verify_loop_crossfade_wav(path: &Path) {
    use kura_engine::value::{Audio, AudioMeta};
    use kura_test_support::testing::source::SyntheticSource;
    use std::f64::consts::FRAC_PI_2;
    use std::io::{Read, Seek, SeekFrom};
    use std::sync::Arc;

    let frames = AUDIO_SECONDS * AUDIO_RATE;
    let r = AUDIO_RATE;
    let loop_start = 5 * 60 * r;
    let loop_end = 55 * 60 * r;
    let fade = 24_000u64; // 500 ms @ 48 kHz

    let mut f = std::fs::File::open(path).unwrap();
    let mut riff = [0u8; 12];
    f.read_exact(&mut riff).unwrap();
    assert_eq!(&riff[0..4], b"RIFF");
    assert_eq!(&riff[8..12], b"WAVE");

    let mut fmt: Option<(u16, u16, u32, u16, u16)> = None;
    let mut data: Option<(u64, u64)> = None;
    let mut smpl_loop: Option<(u64, u64)> = None;
    let file_len = f.metadata().unwrap().len();
    while f.stream_position().unwrap() + 8 <= file_len {
        let mut hdr = [0u8; 8];
        if f.read_exact(&mut hdr).is_err() {
            break;
        }
        let id = [hdr[0], hdr[1], hdr[2], hdr[3]];
        let size = u64::from(u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]));
        let body = f.stream_position().unwrap();
        let next = body.saturating_add(size).saturating_add(size & 1);
        match &id {
            b"fmt " => {
                let mut b = vec![0u8; size.min(64) as usize];
                f.read_exact(&mut b).unwrap();
                let tag = u16::from_le_bytes([b[0], b[1]]);
                let ch = u16::from_le_bytes([b[2], b[3]]);
                let sr = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
                let align = u16::from_le_bytes([b[12], b[13]]);
                let bits = u16::from_le_bytes([b[14], b[15]]);
                fmt = Some((tag, ch, sr, align, bits));
            }
            b"data" => {
                data = Some((body, size));
            }
            b"smpl" if size >= 60 => {
                let mut b = vec![0u8; 60];
                f.read_exact(&mut b).unwrap();
                let num_loops = u32::from_le_bytes([b[28], b[29], b[30], b[31]]);
                if num_loops > 0 {
                    let s = u32::from_le_bytes([b[44], b[45], b[46], b[47]]);
                    let e = u32::from_le_bytes([b[48], b[49], b[50], b[51]]);
                    smpl_loop = Some((u64::from(s), u64::from(e) + 1));
                }
            }
            _ => {}
        }
        f.seek(SeekFrom::Start(next)).unwrap();
    }

    let (tag, ch, sr, block_align, bits) = fmt.expect("WAV fmt chunk missing");
    let (data_off, data_len) = data.expect("WAV data chunk missing");
    assert_eq!(ch, 2, "{LOOP_XFADE_CASE}: expected stereo");
    assert_eq!(sr, AUDIO_RATE as u32, "{LOOP_XFADE_CASE}: expected 48 kHz");
    assert_eq!(data_len % u64::from(block_align), 0);
    let got_frames = data_len / u64::from(block_align);
    assert_eq!(
        got_frames, frames,
        "{LOOP_XFADE_CASE}: expected {frames} frames, got {got_frames}"
    );
    assert_eq!(
        smpl_loop,
        Some((loop_start, loop_end)),
        "{LOOP_XFADE_CASE}: smpl loop mismatch"
    );

    let is_float = tag == 3;
    let bps = usize::from(bits / 8);
    let tol = match (bits, is_float) {
        (8, false) => 1.0 / 100.0,
        (16, false) => 1.0 / 16_384.0,
        (24, false) => 1.0 / 4_194_304.0,
        _ => 1e-5,
    };
    let read_wav_sample = |file: &mut std::fs::File, frame: u64, c: usize| -> f64 {
        let pos = data_off + frame * u64::from(block_align) + (c * bps) as u64;
        file.seek(SeekFrom::Start(pos)).unwrap();
        let mut buf = [0u8; 4];
        file.read_exact(&mut buf[..bps]).unwrap();
        match (bits, is_float) {
            (8, false) => (f64::from(buf[0]) - 128.0) / 128.0,
            (16, false) => f64::from(i16::from_le_bytes([buf[0], buf[1]])) / 32_768.0,
            (24, false) => {
                let signed = i32::from_le_bytes([0, buf[0], buf[1], buf[2]]) >> 8;
                f64::from(signed) / 8_388_608.0
            }
            (32, false) => {
                f64::from(i32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]])) / 2_147_483_648.0
            }
            (32, true) => f64::from(f32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]])),
            other => panic!("unsupported WAV sample format: {other:?}"),
        }
    };

    let src = Audio::from_source(
        Arc::new(SyntheticSource::new(AUDIO_RATE as u32, 2, frames, 7, MIB)),
        AudioMeta::default(),
    )
    .unwrap();
    let fade_start = loop_end - fade;
    let mut max_delta_from_tail = 0.0f64;
    let mut checked = 0usize;
    for i in [0u64, 1, 1_000, 12_000, fade - 2, fade - 1] {
        let u = (i as f64 + 0.5) / fade as f64;
        let angle = FRAC_PI_2 * u;
        let w_in = kura_engine::math::sin(angle);
        let w_out = kura_engine::math::cos(angle);
        for c in 0..2 {
            let mut tail = [0f32; 1];
            let mut donor = [0f32; 1];
            src.read(c, fade_start + i, &mut tail).unwrap();
            src.read(c, loop_start - fade + i, &mut donor).unwrap();
            let expected = f64::from(tail[0]) * w_out + f64::from(donor[0]) * w_in;
            let actual = read_wav_sample(&mut f, fade_start + i, c);
            assert!(
                (actual - expected).abs() <= tol,
                "{LOOP_XFADE_CASE}: mismatch at i={i} ch={c}: actual={actual} expected={expected} tol={tol}"
            );
            let delta = (actual - f64::from(tail[0])).abs();
            if delta > max_delta_from_tail {
                max_delta_from_tail = delta;
            }
            checked += 1;
        }
    }
    assert!(
        max_delta_from_tail > 0.05,
        "{LOOP_XFADE_CASE}: output tail looks untouched (max_delta={max_delta_from_tail})"
    );
    eprintln!(
        "{LOOP_XFADE_DONE_MARK} frames={got_frames} loop={loop_start}..{loop_end} checked={checked} max_delta={max_delta_from_tail:.4}"
    );
}

fn loop_crossfade_estimate(format: &str, opts: &serde_json::Value) -> u64 {
    let frames = AUDIO_SECONDS * AUDIO_RATE;
    let engine = Engine::new().unwrap();
    let codecs = CodecSet::pinned();
    let shape = kura_engine::Shape::Audio {
        rate: AUDIO_RATE as u32,
        channels: 2,
        frames: kura_engine::Dim::Exact(frames),
    };
    let plan = engine
        .compile(
            &loop_crossfade_graph(),
            &BTreeMap::from([(InputId(0), shape)]),
        )
        .unwrap();
    let spec = EstimateSpec::new(TASKS as u64)
        .stream(OutputId(0))
        .digests(true)
        .input(
            InputId(0),
            Source::Lazy {
                resident: AUDIO_LRU,
            },
        )
        .output(
            OutputId(0),
            Sink::Encode {
                codecs: &codecs,
                format,
                opts,
            },
        );
    engine.estimate(&plan, &spec, None).unwrap().peak
}

fn loop_crossfade_flow(format: &str, opts: &serde_json::Value, out: &Path) -> (u64, u64) {
    use kura_engine::render::cache::{Fingerprint, FingerprintedInput, NodeCache};
    use kura_engine::value::{Audio, AudioMeta};
    use kura_test_support::testing::source::SyntheticSource;
    use std::io::Write;
    use std::sync::Arc;
    let frames = AUDIO_SECONDS * AUDIO_RATE;
    let engine = Engine::new().unwrap();
    let codecs = CodecSet::pinned();
    let src = Arc::new(SyntheticSource::new(
        AUDIO_RATE as u32,
        2,
        frames,
        7,
        AUDIO_LRU,
    ));
    let value = Value::Audio(Arc::new(
        Audio::from_source(src, AudioMeta::default()).unwrap(),
    ));
    let shapes = BTreeMap::from([(InputId(0), value.shape())]);
    let inputs = BTreeMap::from([(
        InputId(0),
        FingerprintedInput {
            value,
            source: Digest([1; 32]),
            fingerprint: Fingerprint(Digest([2; 32])),
        },
    )]);
    let plan = engine.compile(&loop_crossfade_graph(), &shapes).unwrap();
    let mut cache = NodeCache::new(0);
    let mut stream = engine
        .output_stream(&plan, &inputs, &mut cache, OutputId(0), &NoMonitor)
        .unwrap();
    let mut file = std::io::BufWriter::new(std::fs::File::create(out).unwrap());
    let se = codecs
        .encode_stream(&mut stream, format, opts, &mut file, &NoMonitor)
        .unwrap();
    file.flush().unwrap();
    (se.bytes, stream.stats().area.fallbacks)
}

pub(super) fn loop_crossfade_child() {
    let Ok(spec) = std::env::var(CASE_ENV) else {
        return;
    };
    let Some((name, stage)) = spec.split_once(':') else {
        return;
    };
    if name != LOOP_XFADE_CASE || stage == "base" {
        return;
    }
    let path = std::path::PathBuf::from(std::env::var(FILE_ENV).unwrap());
    let format = std::env::var(FORMAT_ENV).unwrap_or_else(|_| "wav".into());
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(TASKS)
        .build()
        .unwrap();
    let t = std::time::Instant::now();
    let (bytes, fallbacks) =
        pool.install(|| loop_crossfade_flow(&format, &save_opts(&format), &path));
    assert_eq!(fallbacks, 0, "{LOOP_XFADE_CASE}: fallbacks must be 0");
    if format == "wav" {
        verify_loop_crossfade_wav(&path);
    }
    eprintln!(
        "{name}・{format}: {bytes} バイト・fallbacks={fallbacks}・{:.2} 秒",
        t.elapsed().as_secs_f64()
    );
}

pub(super) fn audio_60min_loop_crossfade_save_stays_within_n() {
    let dir = tempfile::tempdir().unwrap();
    let format = "wav";
    let est = loop_crossfade_estimate(format, &save_opts(format));
    let path = dir.path().join("loop-xfade.wav");
    let exe = std::env::current_exe().unwrap();
    let run = |stage: &str| -> Option<(u64, String)> {
        let out = time_l()
            .arg(&exe)
            .args([
                "--exact",
                "mem_smoke::tests::loop_crossfade_child",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
                "-q",
            ])
            .env(CASE_ENV, format!("{LOOP_XFADE_CASE}:{stage}"))
            .env(FILE_ENV, &path)
            .env(FORMAT_ENV, format)
            .output()
            .ok()?;
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "{stage}: {stderr}");
        if stage == "run" {
            assert!(
                stderr.contains(LOOP_XFADE_DONE_MARK),
                "{LOOP_XFADE_CASE}: missing completion marker in child output: {stderr}"
            );
        }
        let footprint = stderr
            .lines()
            .find(|l| l.contains("peak memory footprint"))
            .and_then(|l| l.split_whitespace().next())
            .and_then(|n| n.parse().ok())?;
        Some((footprint, stderr))
    };
    let (Some((base, _)), Some((peak, log))) = (run("base"), run("run")) else {
        eprintln!(
            "/usr/bin/time -l が使えないので、ループクロスフェード保存の煙テストを見送ります"
        );
        return;
    };
    let used = peak.saturating_sub(base);
    let line = log
        .lines()
        .find(|l| l.contains(LOOP_XFADE_CASE))
        .unwrap_or("")
        .to_string();
    eprintln!(
        "{LOOP_XFADE_CASE}・{format}: 通し {:.1} MiB（N {:.1}・見積もり {:.1}）・bound {:.1} MiB・基準 {:.1} MiB・{line}",
        mib(used),
        mib(SAVE_N),
        mib(est),
        mib(bound(est)),
        mib(base),
    );
    assert!(
        used <= SAVE_N,
        "{LOOP_XFADE_CASE}: 実測 {used} バイト > N {SAVE_N}"
    );
    assert!(
        used <= bound(est),
        "{LOOP_XFADE_CASE}: 実測 {used} バイト > 見積もり {est} × 1.25 ＋ 4 MiB"
    );
}

// ---- M13 段 4C（F15）：60 分の音声のエディタの 1 操作（kura-core のエディタの経路） ----

/// 子プロセスに渡すエディタのケース。
pub(super) const EDITOR_CASE: &str = "audio-editor-60min";
/// 同じ通しのあとに、8 段の最小位相のイコライザを足してストリーミングで求解し、アナライザのタイル（48 チャンク）とスペクトログラムの全体を
/// すべて要求し終えるケース（M17 段 9）。
pub(super) const EDITOR_EQ_CASE: &str = "audio-editor-60min-eq";
/// 同じ通しのあとに、コンプ（クリーン）を足してストリーミングで求解し、圧縮量のレベルを曲の全体を見る表示ですべて要求し終える（重ねとメーター。
/// M18 段 6）ケース。
pub(super) const EDITOR_DYN_CASE: &str = "audio-editor-60min-dyn";
/// 子プロセスに渡すアイテムの ID（`FILE_ENV` はライブラリの場所）。
pub(super) const ITEM_ENV: &str = "KURA_MEM_SMOKE_ITEM";
/// 子プロセスが結果の JSON の行の先頭に付ける目印。
pub(super) const RESULT_MARK: &str = "KURA_MEM_SMOKE_RESULT ";
/// エディタの N：保存の N（ソースの LRU の上限 ＋ 128 MiB：窓・作業領域・ストリーミング求解の結果。バックグラウンド処理は保存と
/// 同じく出力を窓ごとに流す）に、エディタの保持量の上限 70 MiB（design-stage46.md §1.7：区間の表示 24 MiB × 2 ＋
/// 波形のレベル 3 つ）を足したもの。
pub(super) const EDITOR_N: u64 = SAVE_N + 70 * MIB;
/// 保持量（`CacheLease::extra`）の上限（A18 と同じ）。
pub(super) const EDITOR_EXTRA: u64 = 70 * MIB;
/// 圧縮量のレベルを出しているときに extra に足す分：ダイナミクスのストア（`DynStore` の LRU 8 MiB。M18 段 6）。
pub(super) const DYN_STORE: u64 = kura_core::edit::editor::audio::dynamics::DYN_STORE_BYTES;
/// スペクトル・スペクトログラムを出しているときに extra に足す分：アナライザとスペクトログラムが分け合うストア
/// （`SpecStore` の LRU。M17 段 9 の利用者の決定で、上限は 70 ＋ 16 ＝ 86 MiB、N も同じだけ足す。ADR-241）。
pub(super) const SPEC_STORE: u64 = kura_core::edit::editor::audio::spec::SPEC_STORE_BYTES;
/// 子が種類ごとに適用する編集操作の数。
pub(super) const EDITOR_STEPS: usize = 8;

/// 子プロセス（音声のエディタ）：`base` はライブラリを開いて実行コンテキストとコーデックセットを作るだけ。`run` は 60 分の WAV を
/// 区間（48 チャンク）の表示で開き、文書（trim → fade → gain → set_loop）を作ってバックグラウンド処理（波形のレベル・ラウドネス）を
/// 済ませ、フェードインの終わり・trim の終わり・ループ点・gain の編集操作を種類ごとに適用し、gain のあとのバックグラウンド処理を済ませて
/// 閉じる。エディタの数（キャッシュ・保持量・確保の見積もりのピークの最大）を 1 行の JSON で標準出力に書く。
/// [`EDITOR_EQ_CASE`] では、閉じる前にイコライザ・アナライザ・スペクトログラムを足す（[`EDITOR_EQ_CASE`] の説明）。
/// [`EDITOR_DYN_CASE`] では、閉じる前にコンプを足して圧縮量のレベルをすべて要求し終える（[`EDITOR_DYN_CASE`] の説明）。
pub(super) fn editor_child() {
    use crate::bench_edit::audio::{self, AudioEditor, Kind};
    let Ok(spec) = std::env::var(CASE_ENV) else {
        return;
    };
    let Some((name, stage)) = spec.split_once(':') else {
        return;
    };
    if name != EDITOR_CASE && name != EDITOR_EQ_CASE && name != EDITOR_DYN_CASE {
        return;
    }
    let with_eq = name == EDITOR_EQ_CASE;
    let with_dyn = name == EDITOR_DYN_CASE;
    let lib = std::path::PathBuf::from(std::env::var(FILE_ENV).unwrap());
    let item: i64 = std::env::var(ITEM_ENV).unwrap().parse().unwrap();
    let session = kura_core::library::LibrarySession::open(
        &lib,
        audio::quiet(),
        audio::services(TASKS, TASKS, None),
    )
    .unwrap();
    session.wait_ready();
    crate::bench_app::settle(&session).unwrap();
    let engine = session.engine().unwrap();
    let budget = engine.runtime().unwrap().budget().total();
    let _codecs = engine.codecs();
    if stage == "base" {
        session.close();
        println!("{RESULT_MARK}{}", json!({ "stage": "base" }));
        return;
    }
    let frames = AUDIO_SECONDS * AUDIO_RATE;
    // 見立てのための数：確保器の目印で、エディタを開いてからの生きている確保（解放した部分を引いた総量）のピークを段ごとに数える
    // （確保器が抱える解放済みの領域は入らない。判定には使わない）
    let meter = crate::ALLOC.meter();
    meter.start(u64::MAX);
    let mut heap = Vec::new();
    // 保持量（extra）も段ごとに：段の終わりの値と、そこまでの最大
    let mut extras: Vec<(String, u64, u64)> = Vec::new();
    let mut phase = |name: &str, ed: &crate::bench_edit::audio::AudioEditor<'_>| {
        heap.push((name.to_string(), meter.peak()));
        meter.reset_peak();
        let now = ed.counts().map_or(0, |c| c.extra);
        extras.push((name.to_string(), now, ed.held.max_extra));
    };
    let t = std::time::Instant::now();
    let mut ed = AudioEditor::open(&session, item, frames).unwrap();
    let open_ms = ed.open_ns as f64 / 1e6;
    let input = ed.opened.cache_bytes;
    phase("open", &ed);
    ed.setup().unwrap();
    phase("setup", &ed);
    let first = ed.settle(true).unwrap();
    phase("work-setup", &ed);
    for kind in Kind::ALL {
        for i in 0..EDITOR_STEPS {
            ed.step(kind, i).unwrap();
        }
        phase(kind.key(), &ed);
    }
    let after = ed.settle(true).unwrap();
    phase("work-gain", &ed);
    let mut eq = serde_json::Value::Null;
    if with_eq {
        use crate::bench_edit::eq::{drive_spectrum, eq_params};
        let t = std::time::Instant::now();
        let info = ed
            .add_eq(eq_params(AUDIO_RATE as u32, 3.0, "minimum"))
            .unwrap();
        assert!(
            info.solving.is_some(),
            "60 分のイコライザがバックグラウンド処理になりません"
        );
        let (slices, _) = ed.solve().unwrap();
        let solve_ms = t.elapsed().as_secs_f64() * 1e3;
        phase("eq-solve", &ed);
        ed.settle(true).unwrap();
        phase("work-eq", &ed);
        let r = drive_spectrum(&mut ed, frames).unwrap();
        phase("spectrum", &ed);
        eq = json!({
            "solve_ms": solve_ms,
            "slices": slices.len(),
            "tiles_ms": r.tiles as f64 / 1e6,
            "spectro_ms": r.spectro as f64 / 1e6,
            "spectro_level": r.level,
        });
    }
    let mut dynamics = serde_json::Value::Null;
    if with_dyn {
        use crate::bench_edit::dynamics::{compress_params, drive_stage};
        let t = std::time::Instant::now();
        let info = ed
            .add_node("audio.compress", 1, compress_params("clean", -20.0))
            .unwrap();
        assert!(
            info.solving.is_some(),
            "60 分のコンプがバックグラウンド処理になりません"
        );
        let (slices, _) = ed.solve().unwrap();
        let solve_ms = t.elapsed().as_secs_f64() * 1e3;
        phase("dyn-solve", &ed);
        ed.settle(true).unwrap();
        phase("work-dyn", &ed);
        let node = ed.added(0).unwrap();
        let r = drive_stage(&mut ed, node, frames).unwrap();
        phase("dyn-stage", &ed);
        dynamics = json!({
            "solve_ms": solve_ms,
            "slices": slices.len(),
            "meter_ms": r.meter as f64 / 1e6,
            "whole_ms": r.whole as f64 / 1e6,
            "stage_slices": r.slices.len(),
        });
    }
    let peak = ed.take_admitted_peak().unwrap();
    let held = ed.held;
    let (restored, _, work_files) = ed.close().unwrap();
    session.close();
    println!(
        "{RESULT_MARK}{}",
        json!({
            "stage": "run",
            "budget": budget,
            "open_ms": open_ms,
            "input_cache_bytes": input,
            "max_cache_bytes": held.max_cache,
            "max_extra_bytes": held.max_extra,
            "max_lease_bytes": held.max_lease,
            "admitted_peak_bytes": peak,
            "first_work_ms": first.loudness.1 as f64 / 1e6,
            "gain_work_ms": after.loudness.1 as f64 / 1e6,
            "restored": restored,
            "work_files": work_files,
            "seconds": t.elapsed().as_secs_f64(),
            "heap_peaks": heap,
            "extra_by_phase": extras,
            "eq": eq,
            "dynamics": dynamics,
        })
    );
}

/// M13 段 4C（F15）：60 分・48 kHz ステレオの 16 ビットの WAV をアプリの取り込みのジョブで新しいライブラリに入れ、子プロセスで
/// kura-core のエディタを通して開いて編集操作を適用する（`editor_child`）。ピークから基準（ライブラリ・実行コンテキスト・コーデックセットを作る
/// だけの子）を引いた量が、N（[`EDITOR_N`]）以下で、エディタの見積もり（キャッシュが持つ量（入力のソースの LRU の上限を含む）の
/// 最大 ＋ 描く前に確保した見積もりのピークの最大 ＋ 保持量（`extra`）の最大）× 1.25 ＋ 4 MiB
/// 以下。保持量は 70 MiB 以下、閉じたら予算と作業用のファイルが戻る。重い
/// （691 MB のファイルを書いて取り込む）ので、ふだんは回さない：
/// `cargo test --release -p kura-devtools mem_smoke::tests::audio_editor_60min -- --ignored --nocapture`。
pub(super) fn audio_editor_60min_stays_within_n() {
    editor_60min(EDITOR_CASE);
}

/// M17 段 9（NFR-17 の続き）：[`audio_editor_60min_stays_within_n`] の通しのあとに、8 段の最小位相のイコライザを足して
/// ストリーミングで求解し、アナライザのタイル（48 チャンク）とスペクトログラムの全体（幅 1,200 px・分ける）をすべて要求し終える。判定は同じ
/// （N・見積もり × 1.25 ＋ 4 MiB・閉じたら戻る）で、N と保持量の上限にはスペクトルのストアの 16 MiB を足す
/// （[`SPEC_STORE`]。保持量は 86 MiB 以下）。重いので、ふだんは回さない：
/// `cargo test --release -p kura-devtools mem_smoke::tests::audio_editor_60min_eq -- --ignored --nocapture`。
pub(super) fn audio_editor_60min_eq_stays_within_n() {
    editor_60min(EDITOR_EQ_CASE);
}

/// M18 段 6（NFR-17 の続き）：[`audio_editor_60min_stays_within_n`] の通しのあとに、コンプ（クリーン）を足してストリーミングで求解し、
/// 圧縮量のレベル（重ねとメーター）を曲の全体を見る表示（幅 1,200 px）ですべて要求し終える。判定は同じで、N と保持量の上限には
/// ダイナミクスのストアの 8 MiB を足す（[`DYN_STORE`]。保持量は 78 MiB 以下）。重いので、ふだんは回さない：
/// `cargo test --release -p kura-devtools mem_smoke::tests::audio_editor_60min_dyn -- --ignored --nocapture`。
pub(super) fn audio_editor_60min_dyn_stays_within_n() {
    editor_60min(EDITOR_DYN_CASE);
}

/// エディタの煙のテストの本体（ケース `case` の子を基準と通しの 2 回起動して照合する）。
pub(super) fn editor_60min(case: &str) {
    use crate::bench_edit::audio;
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    let t = std::time::Instant::now();
    audio::write_wav(
        &src.join("long.wav"),
        AUDIO_RATE as u32,
        AUDIO_SECONDS * AUDIO_RATE,
    )
    .unwrap();
    let lib = dir.path().join("editor.kuralib");
    let item = audio::prepare_library(&lib, &src).unwrap();
    // ライブラリがコピーを持つので、元の WAV は消す
    std::fs::remove_dir_all(&src).unwrap();
    eprintln!(
        "{case}: WAV を書いて取り込んだ（{:.1} 秒）",
        t.elapsed().as_secs_f64()
    );
    let exe = std::env::current_exe().unwrap();
    let run = |stage: &str| -> Option<(u64, serde_json::Value)> {
        let out = time_l()
            .arg(&exe)
            .args([
                "--exact",
                "mem_smoke::tests::editor_child",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
                "-q",
            ])
            .env(CASE_ENV, format!("{case}:{stage}"))
            .env(FILE_ENV, &lib)
            .env(ITEM_ENV, item.to_string())
            .output()
            .ok()?;
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        let footprint = stderr
            .lines()
            .find(|l| l.contains("peak memory footprint"))
            .and_then(|l| l.split_whitespace().next())
            .and_then(|n| n.parse().ok())?;
        assert!(out.status.success(), "{stage}: {stderr}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let got = stdout
            .lines()
            .find_map(|l| l.strip_prefix(RESULT_MARK))
            .and_then(|l| serde_json::from_str(l).ok())
            .unwrap_or_else(|| panic!("{stage}: 結果がありません: {stdout} {stderr}"));
        Some((footprint, got))
    };
    let (Some((base, _)), Some((peak, got))) = (run("base"), run("run")) else {
        eprintln!(
            "/usr/bin/time -l が使えないので、音声のエディタのメモリの煙のテストを見送ります"
        );
        return;
    };
    let used = peak.saturating_sub(base);
    let field = |k: &str| got[k].as_u64().unwrap();
    let (cache, extra, admitted) = (
        field("max_cache_bytes"),
        field("max_extra_bytes"),
        field("admitted_peak_bytes"),
    );
    let est = cache + extra + admitted;
    // スペクトル・スペクトログラムを出すケースは、ストアの範囲だけ上限を足す
    let store = match case {
        EDITOR_EQ_CASE => SPEC_STORE,
        EDITOR_DYN_CASE => DYN_STORE,
        _ => 0,
    };
    let (n, extra_cap) = (EDITOR_N + store, EDITOR_EXTRA + store);
    eprintln!(
        "{case}: 通し {:.1} MiB（N {:.1}・見積もり {:.1} ＝ キャッシュ {:.1}（入力のソースの LRU {:.1} を含む）＋ 確保の見積もりの\
         ピーク {:.1} ＋ 保持量 {:.1}。見積もり × 1.25 ＋ 4 MiB を {:+.1} MiB）・基準 {:.1} MiB・開く {:.1} ms・\
         バックグラウンド処理 {:.0} ms（文書を作ったあと）／{:.0} ms（gain のあと）・予算 {:.0} MiB・子 {:.1} 秒",
        mib(used),
        mib(n),
        mib(est),
        mib(cache),
        mib(field("input_cache_bytes")),
        mib(admitted),
        mib(extra),
        (used as f64 - bound(est) as f64) / MIB as f64,
        mib(base),
        got["open_ms"].as_f64().unwrap_or(0.0),
        got["first_work_ms"].as_f64().unwrap_or(0.0),
        got["gain_work_ms"].as_f64().unwrap_or(0.0),
        mib(field("budget")),
        got["seconds"].as_f64().unwrap_or(0.0),
    );
    // 見立て：生きている確保のピーク（段ごと）。通しとの差は、確保器が抱える解放済みの領域・スタックなど
    let heap: Vec<(String, u64)> = got["heap_peaks"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|p| Some((p[0].as_str()?.to_string(), p[1].as_u64()?)))
                .collect()
        })
        .unwrap_or_default();
    if !got["eq"].is_null() {
        eprintln!("{case}: イコライザ・スペクトル {}", got["eq"]);
    }
    if !got["dynamics"].is_null() {
        eprintln!("{case}: コンプ・圧縮量のレベル {}", got["dynamics"]);
    }
    // 見立て：保持量（段の終わり・そこまでの最大。MiB）
    if let Some(a) = got["extra_by_phase"].as_array() {
        eprintln!(
            "{case}: 保持量（段の終わり／そこまでの最大） {}",
            a.iter()
                .filter_map(|p| Some(format!(
                    "{} {:.1}／{:.1}",
                    p[0].as_str()?,
                    mib(p[1].as_u64()?),
                    mib(p[2].as_u64()?)
                )))
                .collect::<Vec<_>>()
                .join("・")
        );
    }
    let heap_max = heap.iter().map(|(_, b)| *b).max().unwrap_or(0);
    eprintln!(
        "{case}: 生きている確保のピーク {:.1} MiB（{}）・通しとの差 {:.1} MiB",
        mib(heap_max),
        heap.iter()
            .map(|(n, b)| format!("{n} {:.1}", mib(*b)))
            .collect::<Vec<_>>()
            .join("・"),
        (used as f64 - heap_max as f64) / MIB as f64,
    );
    let mut failed: Vec<String> = Vec::new();
    if used > n {
        failed.push(format!("実測 {used} バイト > N {n}"));
    }
    if used > bound(est) {
        failed.push(format!(
            "実測 {used} バイト > 見積もり {est} × 1.25 ＋ 4 MiB"
        ));
    }
    if extra > extra_cap {
        failed.push(format!("保持量 {extra} バイト > {:.0} MiB", mib(extra_cap)));
    }
    if got["restored"] != true || got["work_files"] != 0 {
        failed.push(format!(
            "閉じたあと予算か作業用のファイルが戻りません: {got}"
        ));
    }
    assert!(failed.is_empty(), "{failed:?}");
}
