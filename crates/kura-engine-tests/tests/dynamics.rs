//! M18 段 1 の計測（どれも `#[ignore]`。`cargo test --release -p kura-engine-tests --test suite dynamics:: -- --ignored --nocapture`）。
//! 試験のダイナミクスの操作 `test.dyn`（`testing::dynamics`）で、サンプルあたりの時間・チェーンのストリーミング求解・表の大きさを測る
//! （docs/editing.md §18.8・§18.9。段 1 で、利得の計算の形・チェーンをまとめて解く API・「コンプ 1 つ」「チェーン」の目標を決めた。
//! 形 ①〜④ を比べた計測はコミット fc68d59 のバージョン。段 6 の計測でここを使う）。
//!
//! - dynamics_sample_timings：処理を直に流すサンプルあたりの時間（表のストリーミング求解＝出力なし、カーネルの描画＝出力あり）。
//! - dynamics_single_timings：コンプ 1 つ（長さは `KURA_DYN_SECS`、既定 300 秒）のストリーミング求解・表示 16 秒・全体のストリーミング。
//! - dynamics_chain_timings：trim → audio.eq（8 段）→ test.dyn（クリーン）→ test.dyn（リミッターの代わり）→ gain。
//! - dynamics_table_sizes：60 分・48／96 kHz・先読み 20 ms の表の大きさ（読み直す過去の前と後）。
//! - limit_single_timings・limit_chain_timings：`audio.limit` 1 つと、本物の操作のチェーン（eq → compress → limit。M18 段 3）。
//! - eq_dynamic_quant_timings・eq_dynamic_single_timings・eq_dynamic_chain_timings：動く EQ（`audio.eq` v2。M18 段 4）の格子・
//!   刻みの計測、動く EQ 1 つ、動く EQ を先頭にしたチェーン。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(clippy::disallowed_methods, clippy::print_stderr)]

use std::collections::BTreeMap;
use std::sync::Arc;

use kura_engine::analysis::{Analysis, AnalyzeCx};
use kura_engine::audio::dynamics::Detection;
use kura_engine::audio::render_all;
use kura_engine::audio::source::AudioSource;
use kura_engine::audio::state::{StatefulKernel, TableBuilder};
use kura_engine::doc::{Graph, InputId, OutputId};
use kura_engine::ops::audio::eq::{Band, BandType, EqParams, Phase, band};
use kura_engine::render::cache::{Fingerprint, FingerprintedInput, NodeCache};
use kura_engine::render::presolve::PresolveJob;
use kura_engine::render::region::Area;
use kura_engine::render::view::ViewRequest;
use kura_engine::render::{Engine, Plan};
use kura_engine::value::{AUDIO_CHUNK, Audio, AudioMeta};
use kura_engine::{Digest, Limits, NoMonitor, Value};
use kura_test_support::testing::dynamics::{
    DynParams, DynState, DynStateParams, OP_ID, machine, solves,
};
use kura_test_support::testing::source::SyntheticSource;
use kura_test_support::testing::stateful::engine as stateful_engine;
use serde_json::json;

const C: u64 = AUDIO_CHUNK as u64;
const RATE: u32 = 48_000;

fn secs() -> u64 {
    std::env::var("KURA_DYN_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(300)
}

/// 振幅を揺らした雑音（ステレオ。包絡 0.03〜1 を 0.5 Hz で。半分ほど圧縮する）と、信号 2 秒のあとの無音。
fn inputs(n: usize) -> [(&'static str, Vec<Vec<f32>>); 2] {
    let mut s = 0x9E37_79B9_7F4A_7C15u64;
    let mut noise = || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        (s >> 40) as f32 / (1u64 << 24) as f32 - 0.5
    };
    let mut wobble = vec![vec![0f32; n]; 2];
    for i in 0..n {
        let t = i as f64 / f64::from(RATE);
        let env = 0.03 + 0.97 * (0.5 + 0.5 * kura_engine::math::sin(std::f64::consts::PI * t));
        for c in wobble.iter_mut() {
            c[i] = noise() * 2.0 * env as f32;
        }
    }
    let mut tail = vec![vec![0f32; n]; 2];
    for i in 0..(2 * RATE as usize).min(n) {
        for c in tail.iter_mut() {
            c[i] = noise();
        }
    }
    [("揺らした雑音", wobble), ("2 秒のあと無音", tail)]
}

fn value(planes: &[Vec<f32>]) -> Value {
    Value::Audio(Arc::new(
        Audio::new(
            RATE,
            planes.iter().cloned().map(Arc::new).collect(),
            AudioMeta::default(),
        )
        .unwrap(),
    ))
}

/// 典型的なコンプ（ピーク・attack 5 ms・release 100 ms・しきい値 −18 dB・比 4・ニー 6 dB）。
fn comp() -> DynParams {
    DynParams {
        attack_ms: 5.0,
        release_ms: 100.0,
        threshold_db: -18.0,
        ratio: 4.0,
        knee_db: 6.0,
        ..DynParams::of(&DynStateParams::default())
    }
}

/// 処理を直に流すサンプルあたりの時間（ns / チャンネルのサンプル）：表のストリーミング求解（`TableBuilder::solve`。出力を作らない）と、
/// カーネルの描画（`render_all`。表から区間を描く。出力あり）。10 秒の 48 kHz ステレオ。
#[test]
#[ignore = "計測（--release -- --ignored --nocapture）"]
fn dynamics_sample_timings() {
    let n = 10 * RATE as usize;
    let limits = Limits::default();
    let cx = AnalyzeCx {
        mon: &NoMonitor,
        limits: &limits,
    };
    let [(wname, wobble), (tname, tail)] = inputs(n);
    let (vw, vt) = (value(&wobble), value(&tail));
    let side = vec![
        band(BandType::LowCut, 100.0, 0.0, 0.707),
        band(BandType::Bell, 3_000.0, 4.0, 1.0),
    ];
    let routes: [(&str, f64, bool); 3] = [
        ("独立", 0.0, false),
        ("リンク", 1.0, false),
        ("M/S", 0.0, true),
    ];
    let per = |p: &DynParams, v: &Value| -> (f64, f64, f64) {
        let Value::Audio(a) = v else { unreachable!() };
        let m = Arc::new(machine(2, RATE, &p.state(), 1.0, 1.0).unwrap());
        let t = std::time::Instant::now();
        let table = TableBuilder::solve(m.clone(), p.grid, v, &cx).unwrap();
        let solve = t.elapsed().as_secs_f64() * 1e9 / (2 * n) as f64;
        let k = StatefulKernel::new(m, p.grid, Arc::new(table), a.clone()).unwrap();
        let t = std::time::Instant::now();
        let out = render_all(&k, AudioMeta::default(), &NoMonitor).unwrap();
        let draw = t.elapsed().as_secs_f64() * 1e9 / (2 * n) as f64;
        // 圧縮した割合（系列が −0.01 dB 未満のサンプル）
        let s = kura_engine::audio::render_series_span(&k, 0, n as u64, &NoMonitor).unwrap();
        let busy = s.iter().flatten().filter(|y| **y < -0.01).count() as f64
            / s.iter().map(Vec::len).sum::<usize>() as f64;
        drop(out);
        (solve, draw, busy)
    };
    eprintln!("| 検出 | 経路 | SC | 先読み | ストリーミング求解 ns | 描画 ns | 圧縮の割合 |");
    eprintln!("|---|---|---|---|---|---|---|");
    for det in [Detection::Peak, Detection::Rms] {
        for (rname, link, ms) in routes {
            for sc in [false, true] {
                for la in [0u64, 240] {
                    let p = DynParams {
                        detection: det,
                        link,
                        mid_side: ms,
                        sidechain: if sc { side.clone() } else { Vec::new() },
                        lookahead: la,
                        ..comp()
                    };
                    let (solve, draw, busy) = per(&p, &vw);
                    eprintln!(
                        "| {det:?} | {rname} | {} | {} | {solve:.1} | {draw:.1} | {:.0}% |",
                        if sc { "2 段" } else { "なし" },
                        if la == 0 { "0" } else { "5 ms" },
                        busy * 100.0
                    );
                }
            }
        }
    }
    let p = comp();
    let (solve, draw, _) = per(&p, &vt);
    let (ws, wd, _) = per(&p, &vw);
    eprintln!(
        "\n{tname}（release の末尾）：ストリーミング求解 {solve:.1} ns（{wname} {ws:.1}）・描画 {draw:.1} ns（{wd:.1}）"
    );
}

/// 合成のソース（48 kHz ステレオ・`frames`）の入力。
fn synthetic(frames: u64) -> (Arc<SyntheticSource>, BTreeMap<InputId, FingerprintedInput>) {
    let src = Arc::new(SyntheticSource::new(RATE, 2, frames, 7, 64 << 20));
    let value = Value::Audio(Arc::new(
        Audio::from_source(src.clone(), AudioMeta::default()).unwrap(),
    ));
    let inputs = BTreeMap::from([(
        InputId(0),
        FingerprintedInput {
            value,
            source: Digest([1; 32]),
            fingerprint: Fingerprint(Digest([2; 32])),
        },
    )]);
    (src, inputs)
}

fn compile(engine: &Engine, g: &Graph, inputs: &BTreeMap<InputId, FingerprintedInput>) -> Plan {
    engine
        .compile(
            g,
            &BTreeMap::from([(InputId(0), inputs[&InputId(0)].value.shape())]),
        )
        .unwrap()
}

fn fresh(inputs: &BTreeMap<InputId, FingerprintedInput>) -> NodeCache {
    let mut cache = NodeCache::new(512 << 20);
    cache.register_external(&inputs[&InputId(0)].value);
    cache
}

/// 1 つの文書の計測：冷えたキャッシュの表示 16 秒（描画の中でストリーミングで求解する）、ストリーミング求解の処理（`PresolveJob`）、解いたあとの表示、
/// 全体の流し（保存と同じ）。ソースを読んだ回数（チャンクの数に対する倍）。
fn measure(engine: &Engine, name: &str, g: &Graph, frames: u64) -> (f64, f64) {
    let (src, inputs) = synthetic(frames);
    let plan = compile(engine, g, &inputs);
    let total = frames.div_ceil(C) as f64;
    let at = frames / 3;
    let req = ViewRequest {
        output: OutputId(0),
        area: Area::span(at, at + 16 * u64::from(RATE)),
        focus: None,
    };
    let mut cache = fresh(&inputs);
    let r0 = src.stats().reads;
    let t = std::time::Instant::now();
    engine
        .render_view(&plan, &inputs, &mut cache, &req, None, &NoMonitor)
        .unwrap();
    let cold = t.elapsed().as_secs_f64();
    let cold_reads = (src.stats().reads - r0) as f64 / total;
    let mut cache = fresh(&inputs);
    let m = engine
        .missing_solves(&plan, &inputs, &cache, OutputId(0))
        .unwrap();
    let tasks = m.tasks.len();
    let r0 = src.stats().reads;
    let t = std::time::Instant::now();
    let mut job = PresolveJob::new(m);
    while !job.is_done() {
        job.step(engine, &plan, &inputs, &mut cache, 16, &NoMonitor)
            .unwrap();
    }
    let solve = t.elapsed().as_secs_f64();
    let solve_reads = (src.stats().reads - r0) as f64 / total;
    let t = std::time::Instant::now();
    engine
        .render_view(&plan, &inputs, &mut cache, &req, None, &NoMonitor)
        .unwrap();
    let warm = t.elapsed().as_secs_f64();
    let r0 = src.stats().reads;
    let t = std::time::Instant::now();
    engine
        .digest_audio_output(&plan, &inputs, &mut cache, OutputId(0), &NoMonitor)
        .unwrap();
    let save = t.elapsed().as_secs_f64();
    let save_reads = (src.stats().reads - r0) as f64 / total;
    eprintln!(
        "| {name} | {cold:.2}（ソース {cold_reads:.1} 倍） | {solve:.2}（処理 {tasks}・ソース {solve_reads:.1} 倍） | {warm:.3} | {save:.2}（ソース {save_reads:.1} 倍） |"
    );
    (solve, save)
}

/// コンプ 1 つ（trim → test.dyn。独立・リンク）。
#[test]
#[ignore = "計測（--release -- --ignored --nocapture）"]
fn dynamics_single_timings() {
    let secs = secs();
    let frames = secs * u64::from(RATE);
    let engine = stateful_engine().unwrap();
    eprintln!("{secs} 秒・48 kHz ステレオ・コンプ 1 つ（ピーク・独立）");
    eprintln!("| 経路 | 冷えた表示 16 秒 | ストリーミング求解 | 解いたあとの表示 | 全体の流し |");
    eprintln!("|---|---|---|---|---|");
    for (lname, link) in [("独立", 0.0), ("リンク", 1.0)] {
        let mut g = Graph::new_single();
        g.push_linear(
            "audio.trim",
            1,
            json!({ "start": 123, "end": frames - 77 }),
            1,
        )
        .unwrap();
        let p = DynParams { link, ..comp() };
        g.push_linear(OP_ID, 1, serde_json::to_value(&p).unwrap(), 2)
            .unwrap();
        measure(&engine, lname, &g, frames);
    }
}

/// コンプ 1 つ（trim → `audio.compress` v1。M18 段 2）：スタイル 3 つ（ピーク・attack 5 ms・release 100 ms・−18 dB・4:1・
/// ニー 6 dB。独立とリンク）。段 1 の `test.dyn` と同じ形・同じ時間になることを確認する。
#[test]
#[ignore = "計測（--release -- --ignored --nocapture）"]
fn compress_single_timings() {
    use kura_engine::ops::audio::compress::{CompressParams, Style};
    let secs = secs();
    let frames = secs * u64::from(RATE);
    let engine = Engine::new().unwrap();
    eprintln!("{secs} 秒・48 kHz ステレオ・audio.compress 1 つ");
    eprintln!("| 経路 | 冷えた表示 16 秒 | ストリーミング求解 | 解いたあとの表示 | 全体の流し |");
    eprintln!("|---|---|---|---|---|");
    for (sname, style) in [
        ("クリーン", Style::Clean),
        ("パンチ", Style::Punch),
        ("オプト", Style::Opto),
    ] {
        for (lname, link) in [("独立", 0.0), ("リンク", 100.0)] {
            let mut g = Graph::new_single();
            g.push_linear(
                "audio.trim",
                1,
                json!({ "start": 123, "end": frames - 77 }),
                1,
            )
            .unwrap();
            let p = CompressParams {
                style,
                attack_ms: 5.0,
                release_ms: 100.0,
                threshold_db: -18.0,
                link,
                ..CompressParams::default()
            };
            g.push_linear("audio.compress", 1, serde_json::to_value(&p).unwrap(), 2)
                .unwrap();
            measure(&engine, &format!("{sname} {lname}"), &g, frames);
        }
    }
}

/// リミッター 1 つ（trim → `audio.limit` v1。M18 段 3）：上限 −1 dBTP・入力の利得 6 dB・先読み 5 ms・release 100 ms。独立と
/// リンク、リンクで先読み 20 ms（合成のソースはほぼ全体が上限を超える）。
#[test]
#[ignore = "計測（--release -- --ignored --nocapture）"]
fn limit_single_timings() {
    use kura_engine::ops::audio::limit::LimitParams;
    let secs = secs();
    let frames = secs * u64::from(RATE);
    let engine = Engine::new().unwrap();
    eprintln!("{secs} 秒・48 kHz ステレオ・audio.limit 1 つ");
    eprintln!("| 経路 | 冷えた表示 16 秒 | ストリーミング求解 | 解いたあとの表示 | 全体の流し |");
    eprintln!("|---|---|---|---|---|");
    for (lname, link, lookahead_ms) in [
        ("独立", 0.0, 5.0),
        ("リンク", 100.0, 5.0),
        ("リンク・先読み 20 ms", 100.0, 20.0),
    ] {
        let mut g = Graph::new_single();
        g.push_linear(
            "audio.trim",
            1,
            json!({ "start": 123, "end": frames - 77 }),
            1,
        )
        .unwrap();
        let p = LimitParams {
            input_gain_db: 6.0,
            lookahead_ms,
            link,
            ..LimitParams::default()
        };
        g.push_linear("audio.limit", 1, serde_json::to_value(&p).unwrap(), 2)
            .unwrap();
        measure(&engine, lname, &g, frames);
    }
}

fn eq8() -> serde_json::Value {
    let freqs = [
        80.0, 160.0, 320.0, 640.0, 1_280.0, 2_560.0, 5_120.0, 10_240.0,
    ];
    let bands: Vec<Band> = freqs
        .iter()
        .enumerate()
        .map(|(i, f)| band(BandType::Bell, *f, if i % 2 == 0 { 3.0 } else { -2.0 }, 1.0))
        .collect();
    serde_json::to_value(EqParams {
        bands,
        phase: Phase::Minimum,
        gain_db: 0.0,
    })
    .unwrap()
}

/// チェーンの計測：trim → audio.eq（8 段）→ test.dyn（クリーン：RMS・リンク・比 3）→ test.dyn（リミッターの代わり：ピーク・
/// 先読み 1.5 ms・attack 0.1 ms・比 ∞）→ gain。
/// 5 分なら、各ノードの表をその入力の値（全体を描いたもの）に直に解いた時間の和（まとめて解いたときの見込みの下限）も出す。
#[test]
#[ignore = "計測（--release -- --ignored --nocapture）"]
fn dynamics_chain_timings() {
    let secs = secs();
    let frames = secs * u64::from(RATE);
    let engine = stateful_engine().unwrap();
    let clean = DynParams {
        detection: Detection::Rms,
        rms_ms: 10.0,
        attack_ms: 10.0,
        release_ms: 120.0,
        threshold_db: -20.0,
        ratio: 3.0,
        knee_db: 6.0,
        link: 1.0,
        ..DynParams::of(&DynStateParams::default())
    };
    let limit = DynParams {
        attack_ms: 0.1,
        release_ms: 50.0,
        threshold_db: -3.0,
        limit: true,
        lookahead: 72,
        link: 1.0,
        ..DynParams::of(&DynStateParams::default())
    };
    let mut g = Graph::new_single();
    g.push_linear(
        "audio.trim",
        1,
        json!({ "start": 123, "end": frames - 77 }),
        1,
    )
    .unwrap();
    g.push_linear("audio.eq", 1, eq8(), 2).unwrap();
    g.push_linear(OP_ID, 1, serde_json::to_value(&clean).unwrap(), 3)
        .unwrap();
    g.push_linear(OP_ID, 1, serde_json::to_value(&limit).unwrap(), 4)
        .unwrap();
    g.push_linear("audio.gain", 1, json!({ "db": -0.5 }), 5)
        .unwrap();
    eprintln!("{secs} 秒・48 kHz ステレオ・チェーン");
    eprintln!(
        "| チェーン | 冷えた表示 16 秒 | ストリーミング求解 | 解いたあとの表示 | 全体の流し |"
    );
    eprintln!("|---|---|---|---|---|");
    let before = (solves(&clean.state()), solves(&limit.state()));
    let (solve, _) = measure(&engine, "eq → comp → limit", &g, frames);
    eprintln!(
        "表を解いた数：comp {}・limit {}",
        solves(&clean.state()) - before.0,
        solves(&limit.state()) - before.1
    );
    if secs > 600 {
        return;
    }
    // 下限：各ノードの表を、その入力の値（全体を描いたもの）に直に解いた時間の和
    let (_, inputs) = synthetic(frames);
    let plan = compile(&engine, &g, &inputs);
    let m = engine
        .missing_solves(&plan, &inputs, &fresh(&inputs), OutputId(0))
        .unwrap();
    let limits = Limits::default();
    let cx = AnalyzeCx {
        mon: &NoMonitor,
        limits: &limits,
    };
    let mut sum = 0.0;
    for (k, task) in m.tasks.iter().enumerate() {
        // 表のノードの入力：その前までの文書を全体で描いた値
        let at = g.nodes.iter().position(|n| n.id == task.node).unwrap();
        let mut head = Graph::new_single();
        for n in &g.nodes[..at] {
            head.push_linear(&n.op, n.v, n.params.clone(), n.seed)
                .unwrap();
        }
        let hp = compile(&engine, &head, &inputs);
        let mut cache = fresh(&inputs);
        let v = engine
            .render_cached(
                &hp,
                &inputs,
                &mut cache,
                &kura_engine::render::cache::RenderOptions::default(),
                &NoMonitor,
            )
            .unwrap()
            .outputs
            .swap_remove(0)
            .value;
        let a = engine
            .analyses()
            .resolve(task.need.id, Some(task.need.v))
            .unwrap();
        let t = std::time::Instant::now();
        a.run_any(&task.need.params, &v, &cx).unwrap();
        let s = t.elapsed().as_secs_f64();
        eprintln!("表 {k}（{}）を値に直に解く：{s:.2} 秒", task.need.id);
        sum += s;
    }
    eprintln!(
        "直に解いた和（まとめて解く見込みの下限）{sum:.2} 秒・今のストリーミング求解 {solve:.2} 秒"
    );
}

/// 本物の操作のチェーン（M18 段 3）：trim → audio.eq（8 段）→ audio.compress（クリーン：RMS 10 ms・attack 10 ms・release 120 ms・
/// −20 dB・3:1・ニー 6 dB・リンク）→ audio.limit（−1 dBTP・入力の利得 3 dB・先読み 1.5 ms・release 50 ms・リンク）→ gain。
#[test]
#[ignore = "計測（--release -- --ignored --nocapture）"]
fn limit_chain_timings() {
    use kura_engine::ops::audio::compress::{CompressParams, Ratio, Style};
    use kura_engine::ops::audio::limit::LimitParams;
    let secs = secs();
    let frames = secs * u64::from(RATE);
    let engine = Engine::new().unwrap();
    let clean = CompressParams {
        style: Style::Clean,
        detection: Detection::Rms,
        attack_ms: 10.0,
        release_ms: 120.0,
        threshold_db: -20.0,
        ratio: Ratio::Finite(3.0),
        knee_db: 6.0,
        link: 100.0,
        ..CompressParams::default()
    };
    let limit = LimitParams {
        ceiling_db: -1.0,
        input_gain_db: 3.0,
        lookahead_ms: 1.5,
        release_ms: 50.0,
        link: 100.0,
    };
    let mut g = Graph::new_single();
    g.push_linear(
        "audio.trim",
        1,
        json!({ "start": 123, "end": frames - 77 }),
        1,
    )
    .unwrap();
    g.push_linear("audio.eq", 1, eq8(), 2).unwrap();
    g.push_linear(
        "audio.compress",
        1,
        serde_json::to_value(&clean).unwrap(),
        3,
    )
    .unwrap();
    g.push_linear("audio.limit", 1, serde_json::to_value(&limit).unwrap(), 4)
        .unwrap();
    g.push_linear("audio.gain", 1, json!({ "db": -0.5 }), 5)
        .unwrap();
    eprintln!("{secs} 秒・48 kHz ステレオ・本物のチェーン");
    eprintln!(
        "| チェーン | 冷えた表示 16 秒 | ストリーミング求解 | 解いたあとの表示 | 全体の流し |"
    );
    eprintln!("|---|---|---|---|---|");
    measure(&engine, "eq → compress → limit", &g, frames);
}

/// 表の大きさ（60 分・48／96 kHz ステレオ・先読み 20 ms・格子 C）：今（読み直す過去）と前（先読みの列を状態に持つ形。
/// 列は組のチャンネルごとに先読みの長さの f64）。
#[test]
#[ignore = "計測（--release -- --ignored --nocapture）"]
fn dynamics_table_sizes() {
    for rate in [48_000u32, 96_000] {
        for (lname, link) in [("独立", 0.0), ("リンク", 1.0)] {
            let la = u64::from(rate) / 50;
            let p = DynParams {
                lookahead: la,
                link,
                ..comp()
            };
            let frames = 3_600 * u64::from(rate);
            let shape = kura_engine::shape::Shape::Audio {
                rate,
                channels: 2,
                frames: kura_engine::shape::Dim::Exact(frames),
            };
            let now = DynState::estimate(&p.state(), &shape).bytes;
            let grids = frames.div_ceil(p.grid);
            // 前の形：格子ごと・チャンネルごとに先読みの列（f64）
            let ring = grids * 2 * la * 8;
            eprintln!(
                "{rate} Hz・{lname}・先読み {la}：今 {:.2} MB／前 {:.1} MB",
                now as f64 / 1e6,
                (now + ring) as f64 / 1e6
            );
        }
    }
}

/// オプトの入力に応じた release の軌跡（M18 段 2 で定数を決めるのに使った）：1 kHz の正弦のピーク（ピーク −3 dBFS の 0.2 秒・
/// 1.5 秒、−15 dBFS の 0.2 秒）と −40 dBFS の谷。RMS・しきい値 −24 dB・比 4・ニー 0・attack 10 ms・release 500 ms で、
/// クリーンとオプトの定数の候補（速い側 = release × 割合、深さ dB）の圧縮量を素朴な参照（`testing::dynamics::reference`）で
/// 求め、ピークの終わりから圧縮量が半分・3 dB・1 dB・0 になるまでの時間を出す。`KURA_DYN_TRACE` にパスを渡すと 10 ms ごとの
/// 圧縮量を CSV で書く。
#[test]
#[ignore = "計測（--release -- --ignored --nocapture）"]
fn dynamics_opto_traces() {
    use kura_engine::ops::audio::compress::{CompressParams, Style};
    use kura_test_support::testing::dynamics::reference;
    let r = f64::from(RATE);
    // (始まり秒, 長さ秒, ピーク dBFS)
    let bursts = [(0.5, 0.2, -3.0), (2.7, 1.5, -3.0), (6.7, 0.2, -15.0)];
    let n = (9.2 * r) as usize;
    let mut x = vec![0f32; n];
    for (i, v) in x.iter_mut().enumerate() {
        let t = i as f64 / r;
        let db = bursts
            .iter()
            .find(|(s, d, _)| t >= *s && t < s + d)
            .map_or(-40.0, |b| b.2);
        let amp = kura_engine::math::db_to_gain(db);
        *v = (amp * kura_engine::math::sin(2.0 * std::f64::consts::PI * 1_000.0 * t)) as f32;
    }
    let a = Audio::new(RATE, vec![Arc::new(x)], AudioMeta::default()).unwrap();
    let base = CompressParams {
        style: Style::Opto,
        detection: Detection::Rms,
        threshold_db: -24.0,
        ratio: kura_engine::ops::audio::compress::Ratio::Finite(4.0),
        knee_db: 0.0,
        attack_ms: 10.0,
        release_ms: 500.0,
        ..CompressParams::default()
    };
    let candidates: [(&str, Option<(f64, f64)>); 7] = [
        ("クリーン", None),
        ("オプト 0.1・12 dB（原案）", Some((0.1, 12.0))),
        ("オプト 0.2・12 dB", Some((0.2, 12.0))),
        ("オプト 0.05・12 dB", Some((0.05, 12.0))),
        ("オプト 0.1・6 dB", Some((0.1, 6.0))),
        ("オプト 0.1・24 dB", Some((0.1, 24.0))),
        ("オプト 0.2・6 dB", Some((0.2, 6.0))),
    ];
    let mut traces = Vec::new();
    eprintln!("\n| 定数 | ピーク | 最大の圧縮量 | 半分 | 3 dB | 1 dB | 0 |");
    eprintln!("|---|---|---|---|---|---|---|");
    for (name, c) in candidates {
        let mut p = DynParams::of_compress(&base, RATE, 1);
        match c {
            None => p.program_release_ms = 0.0,
            Some((f, d)) => {
                p.program_release_ms = base.release_ms * f;
                p.program_depth_db = d;
            }
        }
        let (_, series) = reference(&p, &a).unwrap();
        let y: Vec<f64> = series[0].iter().map(|v| -f64::from(*v)).collect();
        for (k, (s, d, _)) in bursts.iter().enumerate() {
            let end = ((s + d) * r) as usize;
            let peak = y[end - 1];
            let after = |lim: f64| {
                y[end..]
                    .iter()
                    .position(|v| *v <= lim)
                    .map_or("—".to_string(), |i| {
                        format!("{:.0} ms", i as f64 / r * 1e3)
                    })
            };
            eprintln!(
                "| {name} | {} | {peak:.1} dB | {} | {} | {} | {} |",
                ["−3 dBFS 0.2 秒", "−3 dBFS 1.5 秒", "−15 dBFS 0.2 秒"][k],
                after(peak / 2.0),
                after(3.0),
                after(1.0),
                after(0.0),
            );
        }
        traces.push((name, y));
    }
    if let Ok(path) = std::env::var("KURA_DYN_TRACE") {
        let step = (r / 100.0) as usize;
        let mut csv = String::from("t");
        for (name, _) in &traces {
            csv.push(',');
            csv.push_str(name);
        }
        csv.push('\n');
        for i in (0..n).step_by(step) {
            csv.push_str(&format!("{:.2}", i as f64 / r));
            for (_, y) in &traces {
                csv.push_str(&format!(",{:.3}", y[i]));
            }
            csv.push('\n');
        }
        std::fs::write(path, csv).unwrap();
    }
}

/// 動く EQ の 8 バンド（M18 段 4）：ローシェルフ・ベル 6・ハイシェルフのうち 4 つが動く（下げる 3・上げる 1）。`ms` なら動く
/// ベル 2 つを M・S に。`dynamic` が偽なら動きを外した同じバンド。
fn eq8_dynamic(ms: bool, dynamic: bool) -> EqParams {
    use kura_engine::ops::audio::eq::{BandChannel, moving};
    let mut bands = vec![
        moving(
            band(BandType::LowShelf, 80.0, 3.0, 0.707),
            -30.0,
            -6.0,
            10.0,
            150.0,
            4.0,
        ),
        band(BandType::Bell, 160.0, -2.0, 1.0),
        moving(
            band(BandType::Bell, 320.0, 3.0, 1.0),
            -24.0,
            4.0,
            5.0,
            100.0,
            2.0,
        ),
        band(BandType::Bell, 640.0, -2.0, 1.0),
        moving(
            band(BandType::Bell, 1_280.0, 3.0, 1.0),
            -30.0,
            -8.0,
            1.0,
            80.0,
            4.0,
        ),
        band(BandType::Bell, 2_560.0, -2.0, 1.0),
        band(BandType::Bell, 5_120.0, 3.0, 1.0),
        moving(
            band(BandType::HighShelf, 10_240.0, -2.0, 0.707),
            -36.0,
            -6.0,
            0.5,
            50.0,
            8.0,
        ),
    ];
    if ms {
        bands[2].channel = BandChannel::Mid;
        bands[4].channel = BandChannel::Side;
    }
    if !dynamic {
        for b in &mut bands {
            b.dynamic = None;
        }
    }
    EqParams {
        bands,
        phase: Phase::Minimum,
        gain_db: 0.0,
    }
}

/// 動く EQ（M18 段 4）の格子 G・刻み Δ の計測：G・Δ ごとに、表のストリーミング求解・カーネルの描画の時間（ns / チャンネルのサンプル）と、
/// 出力の差（差のパワー ÷ 理想の出力のパワー（dB）・差の最大（dBFS））。差は 3 つ：理想（G = 1・Δ = 0.001 dB。G = 1 は
/// 毎サンプルの包絡線）との差、
/// 格子だけの差（同じ G で Δ = 0.001 の出力との差を除いた、Δ = 0.001 で G の出力と理想の差）、刻みだけの差（同じ G で
/// Δ = 0.001 の出力との差）。動きを外した同じ 8 バンド（`EqMachine`）を比べに出す。10 秒の 48 kHz ステレオ（揺らした雑音）。
#[test]
#[ignore = "計測（--release -- --ignored --nocapture）"]
fn eq_dynamic_quant_timings() {
    use kura_engine::audio::state::Stateful;
    use kura_engine::ops::audio::eq::{EqMachine, resolve};
    use kura_engine::ops::audio::eq_dynamic::{DynEqMachine, Quant};
    let n = 10 * RATE as usize;
    let limits = Limits::default();
    let cx = AnalyzeCx {
        mon: &NoMonitor,
        limits: &limits,
    };
    let [(_, wobble), _] = inputs(n);
    let v = value(&wobble);
    let Value::Audio(a) = &v else { unreachable!() };
    let grid = kura_engine::audio::state::STATE_GRID;
    // 3 回流して最小の時間（キャッシュは温まる）と、1 回目（キャッシュが冷えた）のストリーミング求解
    let cold = std::cell::Cell::new(0f64);
    let run = |m: Arc<dyn Stateful>| -> (f64, f64, Vec<Vec<f32>>) {
        let (mut solve, mut draw) = (f64::MAX, f64::MAX);
        let mut planes = Vec::new();
        for i in 0..3 {
            let t = std::time::Instant::now();
            let table = TableBuilder::solve(m.clone(), grid, &v, &cx).unwrap();
            let ns = t.elapsed().as_secs_f64() * 1e9 / (2 * n) as f64;
            if i == 0 {
                cold.set(ns);
            }
            solve = solve.min(ns);
            let k = StatefulKernel::new(m.clone(), grid, Arc::new(table), a.clone()).unwrap();
            let t = std::time::Instant::now();
            let out = render_all(&k, AudioMeta::default(), &NoMonitor).unwrap();
            draw = draw.min(t.elapsed().as_secs_f64() * 1e9 / (2 * n) as f64);
            let Value::Audio(o) = out else { unreachable!() };
            planes = (0..2)
                .map(|c| {
                    let mut p = vec![0f32; n];
                    o.read(c, 0, &mut p).unwrap();
                    p
                })
                .collect();
        }
        (solve, draw, planes)
    };
    // 差のパワー（dB。`power` に対する比）と差の最大（dBFS）
    let diff = |x: &[Vec<f32>], y: &[Vec<f32>], power: f64| -> (f64, f64) {
        let (mut e2, mut emax) = (0f64, 0f64);
        for (p, q) in x.iter().flatten().zip(y.iter().flatten()) {
            let e = f64::from(*p) - f64::from(*q);
            e2 += e * e;
            emax = emax.max(e.abs());
        }
        (10.0 * (e2 / power).log10(), 20.0 * emax.log10())
    };
    let fine = 0.001;
    for (route, ms) in [("独立", false), ("M/S", true)] {
        let still = resolve(&eq8_dynamic(ms, false), RATE, 2).unwrap();
        let (s0, d0, _) = run(Arc::new(EqMachine::new(&still, 2, 1.0)));
        let r = resolve(&eq8_dynamic(ms, true), RATE, 2).unwrap();
        let with = |g: u64, step_db: f64| {
            run(Arc::new(
                DynEqMachine::with_quant(&r, 2, 1.0, RATE, Quant { grid: g, step_db }).unwrap(),
            ))
        };
        let (_, _, ideal) = with(1, fine);
        let power: f64 = ideal.iter().flatten().map(|x| f64::from(*x).powi(2)).sum();
        eprintln!(
            "\n{route}（8 バンド・4 つ動く）：動かない 8 バンド ストリーミング求解 {s0:.1} ns・描画 {d0:.1} ns"
        );
        // 係数 1 つの設計の計算コスト（型ごと）
        for b in r.bands.iter().filter_map(|b| b.dynamic.as_ref()) {
            let reps = 100_000;
            let t = std::time::Instant::now();
            let mut acc = 0f64;
            for i in 0..reps {
                let s = kura_engine::ops::audio::eq_dynamic::design(
                    b,
                    b.gain_db - (i % 600) as f64 * 0.05,
                );
                acc += s.b0;
            }
            let ns = t.elapsed().as_secs_f64() * 1e9 / reps as f64;
            eprintln!("設計 {:?}：{ns:.0} ns / 段（{acc:.1}）", b.kind);
        }
        eprintln!(
            "| G | Δ dB | ストリーミング求解 ns（冷えた） | 描画 ns | 理想との差 dB | 差の最大 dBFS | 格子だけ dB（最大） | 刻みだけ dB（最大） |"
        );
        eprintln!("|---|---|---|---|---|---|---|---|");
        for g in [1u64, 4, 8, 16, 32, 64] {
            let (_, _, base) = with(g, fine);
            let (gp, gm) = diff(&base, &ideal, power);
            for step_db in [0.01, 0.02, 0.05, 0.1] {
                let (s, d, got) = with(g, step_db);
                let c = cold.get();
                let (ep, em) = diff(&got, &ideal, power);
                let (sp, sm) = diff(&got, &base, power);
                eprintln!(
                    "| {g} | {step_db} | {s:.1}（{c:.1}） | {d:.1} | {ep:.1} | {em:.1} | {gp:.1}（{gm:.1}） | {sp:.1}（{sm:.1}） |"
                );
            }
        }
    }
}

/// 動く EQ 1 つ（trim → `audio.eq` v2。M18 段 4）：8 バンド・4 つ動く（独立・M/S）と、動きを外した同じ 8 バンド。
#[test]
#[ignore = "計測（--release -- --ignored --nocapture）"]
fn eq_dynamic_single_timings() {
    let secs = secs();
    let frames = secs * u64::from(RATE);
    let engine = Engine::new().unwrap();
    eprintln!("{secs} 秒・48 kHz ステレオ・audio.eq v2 1 つ（8 バンド）");
    eprintln!("| 経路 | 冷えた表示 16 秒 | ストリーミング求解 | 解いたあとの表示 | 全体の流し |");
    eprintln!("|---|---|---|---|---|");
    for (name, ms, dynamic) in [
        ("動かない", false, false),
        ("4 つ動く・独立", false, true),
        ("4 つ動く・M/S", true, true),
    ] {
        let mut g = Graph::new_single();
        g.push_linear(
            "audio.trim",
            1,
            json!({ "start": 123, "end": frames - 77 }),
            1,
        )
        .unwrap();
        g.push_linear(
            "audio.eq",
            2,
            serde_json::to_value(eq8_dynamic(ms, dynamic)).unwrap(),
            2,
        )
        .unwrap();
        measure(&engine, name, &g, frames);
    }
}

/// 動く EQ を先頭にした本物のチェーン（M18 段 4）：trim → audio.eq v2（8 バンド・4 つ動く）→ audio.compress（クリーン）→
/// audio.limit → gain（`limit_chain_timings` の eq を動く EQ にしたもの）。
#[test]
#[ignore = "計測（--release -- --ignored --nocapture）"]
fn eq_dynamic_chain_timings() {
    use kura_engine::ops::audio::compress::{CompressParams, Ratio, Style};
    use kura_engine::ops::audio::limit::LimitParams;
    let secs = secs();
    let frames = secs * u64::from(RATE);
    let engine = Engine::new().unwrap();
    let clean = CompressParams {
        style: Style::Clean,
        detection: Detection::Rms,
        attack_ms: 10.0,
        release_ms: 120.0,
        threshold_db: -20.0,
        ratio: Ratio::Finite(3.0),
        knee_db: 6.0,
        link: 100.0,
        ..CompressParams::default()
    };
    let limit = LimitParams {
        ceiling_db: -1.0,
        input_gain_db: 3.0,
        lookahead_ms: 1.5,
        release_ms: 50.0,
        link: 100.0,
    };
    let mut g = Graph::new_single();
    g.push_linear(
        "audio.trim",
        1,
        json!({ "start": 123, "end": frames - 77 }),
        1,
    )
    .unwrap();
    g.push_linear(
        "audio.eq",
        2,
        serde_json::to_value(eq8_dynamic(false, true)).unwrap(),
        2,
    )
    .unwrap();
    g.push_linear(
        "audio.compress",
        1,
        serde_json::to_value(&clean).unwrap(),
        3,
    )
    .unwrap();
    g.push_linear("audio.limit", 1, serde_json::to_value(&limit).unwrap(), 4)
        .unwrap();
    g.push_linear("audio.gain", 1, json!({ "db": -0.5 }), 5)
        .unwrap();
    eprintln!("{secs} 秒・48 kHz ステレオ・動く EQ のチェーン");
    eprintln!(
        "| チェーン | 冷えた表示 16 秒 | ストリーミング求解 | 解いたあとの表示 | 全体の流し |"
    );
    eprintln!("|---|---|---|---|---|");
    measure(&engine, "eq（動く）→ compress → limit", &g, frames);
}
