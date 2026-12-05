//! M18 段 1 の測り（どれも `#[ignore]`。`cargo test --release -p kura-engine --test suite dynamics:: -- --ignored --nocapture`）。
//! 試験のダイナミクスの操作 `test.dyn`（`testing::dynamics`）で、利得の計算の形 ①〜④・鎖の流し解き・表の大きさを測り、
//! docs/editing.md §18.8・§18.9 の決めごと（利得の計算の形・鎖をまとめて解く口・「コンプ 1 つ」「鎖」の目標）に使う。
//!
//! - dynamics_sample_timings：処理を直に流す標本あたりの時間（表の流し解き＝出力なし、核の描画＝出力あり）。
//! - dynamics_single_timings：コンプ 1 つ（長さは `KURA_DYN_SECS`、既定 300 秒）の流し解き・表示 16 秒・全体の流し。
//! - dynamics_chain_timings：trim → audio.eq（8 段）→ test.dyn（クリーン）→ test.dyn（リミッターの代わり）→ gain。
//! - dynamics_table_sizes：60 分・48／96 kHz・先読み 20 ms の表の大きさ（読み直す過去の前と後）。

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
use kura_engine::testing::dynamics::{
    Dyn, DynParams, DynState, DynStateParams, GainForm, OP_ID, solves,
};
use kura_engine::testing::source::SyntheticSource;
use kura_engine::testing::stateful::engine as stateful_engine;
use kura_engine::value::{AUDIO_CHUNK, Audio, AudioMeta};
use kura_engine::{Digest, Limits, NoMonitor, Value};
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
fn comp(form: GainForm) -> DynParams {
    DynParams {
        attack_ms: 5.0,
        release_ms: 100.0,
        threshold_db: -18.0,
        ratio: 4.0,
        knee_db: 6.0,
        form,
        ..DynParams::of(&DynStateParams::default())
    }
}

const FORMS: [(&str, GainForm); 4] = [
    ("①", GainForm::Exact),
    ("②", GainForm::Skip),
    ("③", GainForm::Approx),
    ("④", GainForm::Decimate),
];

/// 処理を直に流す標本あたりの時間（ns / チャンネルの標本）：表の流し解き（`TableBuilder::solve`。出力を作らない）と、
/// 核の描画（`render_all`。表から区間を描く。出力あり）。10 秒の 48 kHz ステレオ。
#[test]
#[ignore = "測り（--release -- --ignored --nocapture）"]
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
        let m = Arc::new(Dyn::new(2, RATE, &p.state(), 1.0, 1.0).unwrap());
        let t = std::time::Instant::now();
        let table = TableBuilder::solve(m.clone(), p.grid, v, &cx).unwrap();
        let solve = t.elapsed().as_secs_f64() * 1e9 / (2 * n) as f64;
        let k = StatefulKernel::new(m, p.grid, Arc::new(table), a.clone()).unwrap();
        let t = std::time::Instant::now();
        let out = render_all(&k, AudioMeta::default(), &NoMonitor).unwrap();
        let draw = t.elapsed().as_secs_f64() * 1e9 / (2 * n) as f64;
        // 圧縮した割合（系列が −0.01 dB 未満の標本）
        let s = kura_engine::audio::render_series_span(&k, 0, n as u64, &NoMonitor).unwrap();
        let busy = s.iter().flatten().filter(|y| **y < -0.01).count() as f64
            / s.iter().map(Vec::len).sum::<usize>() as f64;
        drop(out);
        (solve, draw, busy)
    };
    eprintln!("| 形 | 検出 | 経路 | SC | 先読み | 流し解き ns | 描画 ns | 圧縮の割合 |");
    eprintln!("|---|---|---|---|---|---|---|---|");
    for (fname, form) in FORMS {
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
                            ..comp(form)
                        };
                        let (solve, draw, busy) = per(&p, &vw);
                        eprintln!(
                            "| {fname} | {det:?} | {rname} | {} | {} | {solve:.1} | {draw:.1} | {:.0}% |",
                            if sc { "2 段" } else { "なし" },
                            if la == 0 { "0" } else { "5 ms" },
                            busy * 100.0
                        );
                    }
                }
            }
        }
    }
    eprintln!("\n{tname}（release の尾。{wname} と比べる）：");
    for (fname, form) in FORMS {
        for snap in [0.0, 1e-4] {
            let p = DynParams {
                snap_db: snap,
                ..comp(form)
            };
            let (solve, draw, _) = per(&p, &vt);
            let (ws, wd, _) = per(&p, &vw);
            eprintln!(
                "{fname} snap {snap}：流し解き {solve:.1} ns（揺らした雑音 {ws:.1}）・描画 {draw:.1} ns（{wd:.1}）"
            );
        }
    }
}

/// 合成の源（48 kHz ステレオ・`frames`）の入力。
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

/// 1 つの文書の測り：冷えたキャッシュの表示 16 秒（描画の中で流し解く）、流し解きの仕事（`PresolveJob`）、解いたあとの表示、
/// 全体の流し（保存と同じ）。源を読んだ回数（チャンクの数に対する倍）。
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
        "| {name} | {cold:.2}（源 {cold_reads:.1} 倍） | {solve:.2}（仕事 {tasks}・源 {solve_reads:.1} 倍） | {warm:.3} | {save:.2}（源 {save_reads:.1} 倍） |"
    );
    (solve, save)
}

/// コンプ 1 つ（trim → test.dyn。形 ①〜④）。
#[test]
#[ignore = "測り（--release -- --ignored --nocapture）"]
fn dynamics_single_timings() {
    let secs = secs();
    let frames = secs * u64::from(RATE);
    let engine = stateful_engine().unwrap();
    eprintln!("{secs} 秒・48 kHz ステレオ・コンプ 1 つ（ピーク・独立）");
    eprintln!("| 形 | 冷えた表示 16 秒 | 流し解き | 解いたあとの表示 | 全体の流し |");
    eprintln!("|---|---|---|---|---|");
    for (fname, form) in FORMS {
        for (lname, link) in [("独立", 0.0), ("リンク", 1.0)] {
            let mut g = Graph::new_single();
            g.push_linear(
                "audio.trim",
                1,
                json!({ "start": 123, "end": frames - 77 }),
                1,
            )
            .unwrap();
            let p = DynParams { link, ..comp(form) };
            g.push_linear(OP_ID, 1, serde_json::to_value(&p).unwrap(), 2)
                .unwrap();
            measure(&engine, &format!("{fname} {lname}"), &g, frames);
        }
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

/// 鎖の測り：trim → audio.eq（8 段）→ test.dyn（クリーン：RMS・リンク・比 3）→ test.dyn（リミッターの代わり：ピーク・
/// 先読み 1.5 ms・attack 0.1 ms・比 ∞）→ gain。形は `KURA_DYN_FORM`（exact・skip・approx・decimate。既定 skip）。
/// 5 分なら、各ノードの表をその入力の値（全体を描いたもの）に直に解いた時間の和（まとめて解いたときの見込みの下限）も出す。
#[test]
#[ignore = "測り（--release -- --ignored --nocapture）"]
fn dynamics_chain_timings() {
    let secs = secs();
    let frames = secs * u64::from(RATE);
    let form = match std::env::var("KURA_DYN_FORM").as_deref() {
        Ok("exact") => GainForm::Exact,
        Ok("approx") => GainForm::Approx,
        Ok("decimate") => GainForm::Decimate,
        _ => GainForm::Skip,
    };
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
        form,
        ..DynParams::of(&DynStateParams::default())
    };
    let limit = DynParams {
        attack_ms: 0.1,
        release_ms: 50.0,
        threshold_db: -3.0,
        limit: true,
        lookahead: 72,
        link: 1.0,
        form,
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
    eprintln!("{secs} 秒・48 kHz ステレオ・鎖（形 {form:?}）");
    eprintln!("| 鎖 | 冷えた表示 16 秒 | 流し解き | 解いたあとの表示 | 全体の流し |");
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
    eprintln!("直に解いた和（まとめて解く見込みの下限）{sum:.2} 秒・今の流し解き {solve:.2} 秒");
}

/// 表の大きさ（60 分・48／96 kHz ステレオ・先読み 20 ms・格子 C）：今（読み直す過去）と前（先読みの列を状態に持つ形。
/// 列は組のチャンネルごとに先読みの長さの f64）。
#[test]
#[ignore = "測り（--release -- --ignored --nocapture）"]
fn dynamics_table_sizes() {
    for rate in [48_000u32, 96_000] {
        for (lname, link) in [("独立", 0.0), ("リンク", 1.0)] {
            let la = u64::from(rate) / 50;
            let p = DynParams {
                lookahead: la,
                link,
                ..comp(GainForm::Skip)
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
