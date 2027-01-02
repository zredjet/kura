//! 表示だけの系列を流す間の確保のピークが、見積もり（`EstimateSpec::series_area`）＋ 小さな定数の内（M18 段 1。
//! docs/editing.md §12.10・§18.8）。数える確保器（このテストのバイナリだけの `#[global_allocator]`）で、gain → `test.dyn`
//! → gain の文書の `test.dyn` の系列を、表を解いたあとに 1 つの窓で流して測る。
//!
//! 系列のストリームは、ノードの入力の窓の値（カーネルが持つ）・チャンクごとの系列・つないだ平面を同時に持つ。前の見積もりは、描いたあとに
//! ノードの入力を落とした帳簿に平面 2 つを足していたので、処理の数が少ないと入力の範囲だけ足りなかった（8 kHz ステレオ・
//! 16 チャンクの窓で、見積もり 17.3 MiB に対してピーク 24.0 MiB。レビューで見つけた）。
//!
//! M18 段 5：系列の数を操作の申告（`Op::series_layout`）で数える。出力のチャンネルの数より多い系列を出す `audio.eq` v2
//! （動くバンド × チャンネル）と、入力・出力の平面を添えたストリーム（`SeriesExtras`・`EstimateSpec::series_extras`）も測る。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr
)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use kura_engine::audio::dynamics::Detection;
use kura_engine::audio::stream::{AudioSink, StreamInfo};
use kura_engine::doc::{Graph, InputId};
use kura_engine::ops::audio::eq::{Band, BandChannel, BandType, Dynamic, EqParams, Phase, band};
use kura_engine::render::cache::{FingerprintedInput, NodeCache};
use kura_engine::render::estimate::{CacheProbe, EstimateSpec, Source};
use kura_engine::render::port::PortSide;
use kura_engine::render::presolve::PresolveJob;
use kura_engine::render::region::{Area, Spans};
use kura_engine::render::series::SeriesExtras;
use kura_engine::testgen::InputGen;
use kura_engine::value::AUDIO_CHUNK;
use kura_engine::{Digest, EngineError, Monitor, NoMonitor};
use kura_test_support::testing::dynamics::{DynParams, DynStateParams, OP_ID};

struct Counting;
static CUR: AtomicU64 = AtomicU64::new(0);
static PEAK: AtomicU64 = AtomicU64::new(0);

fn grow(n: usize) {
    let c = CUR.fetch_add(n as u64, Ordering::Relaxed) + n as u64;
    PEAK.fetch_max(c, Ordering::Relaxed);
}

// SAFETY: System にそのまま渡し、成功した確保の大きさを数えるだけ。
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        // SAFETY: 呼び出し側の規約をそのまま System に渡す。
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            grow(l.size());
        }
        p
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        // SAFETY: 呼び出し側の規約をそのまま System に渡す。
        let p = unsafe { System.alloc_zeroed(l) };
        if !p.is_null() {
            grow(l.size());
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        // SAFETY: 呼び出し側の規約をそのまま System に渡す。
        unsafe { System.dealloc(p, l) };
        CUR.fetch_sub(l.size() as u64, Ordering::Relaxed);
    }
    /// 伸ばす・縮めるときは、新しい領域にコピーしてから古い領域を返すとみなす（その間は両方を持つ）。
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        // SAFETY: 呼び出し側の規約をそのまま System に渡す。
        let q = unsafe { System.realloc(p, l, n) };
        if !q.is_null() {
            grow(n);
            CUR.fetch_sub(l.size() as u64, Ordering::Relaxed);
        }
        q
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

/// 確保のピークが見積もりを超えてよい量（計画・カーネル・窓の表・並列の処理の小さな確保）。`tests/eq_heap.rs` の `EQ_HEAP_SLACK` と
/// 同じ。入力の窓（16 チャンクの 8 kHz ステレオで 8 MiB）の申告漏れはこれを大きく超える。
const SLACK: u64 = 256 << 10;

/// 何も受け取らないストリームの受け取り側。
struct Null;

impl AudioSink for Null {
    fn begin(&mut self, _: &StreamInfo) -> Result<(), EngineError> {
        Ok(())
    }
    fn feed(&mut self, _: u64, _: &[&[f32]], _: &dyn Monitor) -> Result<(), EngineError> {
        Ok(())
    }
    fn finish(&mut self) -> Result<(), EngineError> {
        Ok(())
    }
}

fn mib(b: u64) -> f64 {
    b as f64 / f64::from(1u32 << 20)
}

/// 動くバンド（しきい値 −24 dB・比 4・range `range_db`）。
fn moving(b: Band, range_db: f64, channel: BandChannel) -> Band {
    Band {
        dynamic: Some(Dynamic {
            threshold_db: -24.0,
            range_db,
            attack_ms: 1.0,
            release_ms: 50.0,
            ratio: 4.0,
        }),
        channel,
        ..b
    }
}

/// 動くバンド 4 つの `audio.eq` v2（`mid_side` なら M/S の幅 2）。
fn eq(mid_side: bool) -> serde_json::Value {
    let side = if mid_side {
        BandChannel::Side
    } else {
        BandChannel::Right
    };
    serde_json::to_value(EqParams {
        bands: vec![
            moving(
                band(BandType::Bell, 1_000.0, -1.0, 2.0),
                -9.0,
                BandChannel::All,
            ),
            moving(
                band(BandType::LowShelf, 200.0, 1.0, 0.707),
                6.0,
                BandChannel::All,
            ),
            moving(band(BandType::Bell, 2_500.0, 0.0, 1.0), -6.0, side),
            moving(
                band(BandType::HighShelf, 3_000.0, 0.0, 0.707),
                3.0,
                BandChannel::All,
            ),
            band(BandType::Bell, 500.0, 2.0, 1.0),
        ],
        phase: Phase::Minimum,
        gain_db: 0.0,
    })
    .unwrap()
}

/// 測る組：名前・入力のチャンネルの数・（操作・バージョン・引数）・添える平面。
type Case = (
    &'static str,
    u16,
    (&'static str, u16, serde_json::Value),
    SeriesExtras,
);

/// 引数の組と入力のチャンネルの数・窓ごとに、表を解いてから 1 つの窓の系列を流し、ピークと見積もりを比べる。見つけたものを返す。
fn run_all(tasks: u64) -> Vec<String> {
    let c = AUDIO_CHUNK as u64;
    let engine = kura_test_support::testing::stateful::engine().unwrap();
    let base = DynParams {
        threshold_db: -12.0,
        ..DynParams::of(&DynStateParams::default())
    };
    let dyn_case = |p: DynParams| (OP_ID, 1u16, serde_json::to_value(p).unwrap());
    let none = SeriesExtras::default();
    let both = SeriesExtras {
        input: true,
        output: true,
    };
    let cases: Vec<Case> = vec![
        ("独立・格子 C", 2, dyn_case(base.clone()), none),
        (
            "リンク・RMS",
            2,
            dyn_case(DynParams {
                link: 1.0,
                detection: Detection::Rms,
                ..base.clone()
            }),
            none,
        ),
        (
            "独立・格子 2C・先読み 37",
            2,
            dyn_case(DynParams {
                grid: 2 * c,
                lookahead: 37,
                ..base.clone()
            }),
            none,
        ),
        (
            "M/S・サイドチェーン",
            2,
            dyn_case(DynParams {
                mid_side: true,
                sidechain: vec![band(BandType::LowCut, 150.0, 0.0, 0.707)],
                ..base.clone()
            }),
            none,
        ),
        (
            "3 チャンネル・格子 3·4,096",
            3,
            dyn_case(DynParams {
                grid: 3 * 4_096,
                lookahead: 5,
                ..base.clone()
            }),
            none,
        ),
        // M18 段 5：入力・出力の平面を添える
        ("独立・格子 C・入出力", 2, dyn_case(base.clone()), both),
        (
            "3 チャンネル・先読み 37・入出力",
            3,
            dyn_case(DynParams {
                lookahead: 37,
                ..base.clone()
            }),
            both,
        ),
        // M18 段 5：系列の数が出力のチャンネルより多い EQ（動くバンド 4 × 2 = 8）
        ("EQ v2・L/R", 2, ("audio.eq", 2, eq(false)), none),
        ("EQ v2・M/S", 2, ("audio.eq", 2, eq(true)), none),
        ("EQ v2・L/R・入出力", 2, ("audio.eq", 2, eq(false)), both),
        ("EQ v2・3 チャンネル", 3, ("audio.eq", 2, eq(false)), none),
    ];
    let windows = [(16 * c, 32 * c), (3 * c + 5, 5 * c), (39 * c, 40 * c)];
    let mut found = Vec::new();
    for (name, channels, (op, v, params), extras) in &cases {
        let input = InputGen::AudioNoise {
            rate: 8_000,
            channels: *channels,
            frames: 40 * c,
            seed: 3,
        }
        .generate()
        .unwrap();
        let mut g = Graph::new_single();
        g.push_linear("audio.gain", 1, serde_json::json!({ "db": 6.0 }), 1)
            .unwrap();
        g.push_linear(op, *v, params.clone(), 2).unwrap();
        g.push_linear("audio.gain", 1, serde_json::json!({ "db": -1.0 }), 3)
            .unwrap();
        let node = g.nodes[1].id;
        let plan = engine
            .compile(&g, &BTreeMap::from([(InputId(0), input.shape())]))
            .unwrap();
        let inputs = BTreeMap::from([(
            InputId(0),
            FingerprintedInput::new(input.clone(), Digest([4; 32])).unwrap(),
        )]);
        let mut cache = NodeCache::new(512 << 20);
        let m = engine
            .missing_port_solves(&plan, &inputs, &cache, node, PortSide::Output)
            .unwrap();
        let mut job = PresolveJob::new(m);
        while !job.is_done() {
            job.step(&engine, &plan, &inputs, &mut cache, 4, &NoMonitor)
                .unwrap();
        }
        for (s, e) in windows {
            let est = engine
                .estimate(
                    &plan,
                    &EstimateSpec::new(tasks)
                        .all_inputs(&plan, Source::Held)
                        .series_area(node, Area::span(s, e))
                        .series_extras(*extras),
                    Some(CacheProbe {
                        cache: &cache,
                        inputs: &inputs,
                    }),
                )
                .unwrap();
            let spans = Spans::one(s, e);
            let before = CUR.load(Ordering::Relaxed);
            PEAK.store(before, Ordering::Relaxed);
            engine
                .stream_node_series_with(
                    &plan,
                    &inputs,
                    &mut cache,
                    node,
                    Some(&spans),
                    *extras,
                    &mut Null,
                    &NoMonitor,
                )
                .unwrap();
            let used = PEAK.load(Ordering::Relaxed).saturating_sub(before);
            if used > est.peak.saturating_add(SLACK) {
                found.push(format!(
                    "{tasks} スレッド・{name}・窓 [{s}, {e})：山 {:.2} MiB が見積もり {:.2} MiB を超えた",
                    mib(used),
                    mib(est.peak)
                ));
            }
        }
    }
    found
}

/// ピークは大域のカウンターで測るので、このバイナリのテストはこの 1 本だけにする。大域のプール（見積もりの処理の数はそのスレッドの
/// 数）と、1 スレッドのプール（見積もりが最も締まる）で測る。
#[test]
#[allow(clippy::disallowed_methods)]
fn series_heap_stays_within_the_estimate() {
    let mut found = run_all(rayon::current_num_threads() as u64);
    let one = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .unwrap();
    found.extend(one.install(|| run_all(1)));
    let two = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .build()
        .unwrap();
    found.extend(two.install(|| run_all(2)));
    assert!(found.is_empty(), "\n{}", found.join("\n"));
}
