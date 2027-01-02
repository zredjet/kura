//! M18 段 1（E54）：表示だけの系列を流す API（`Engine::stream_node_series`）。docs/editing.md §18.8・§17。
//!
//! - series_stream_like_the_reference：gain → `test.dyn` → gain のチェーンで、`test.dyn` のノードの系列（圧縮量）を全体と区間
//!   （チャンクの途中から・境の 2 フレーム・離れた 2 つ・最後の半端なチャンク）で流した値が、ノードの入力（gain まで描いた値）に
//!   素朴な参照を適用した系列とビット一致する（窓は `stream_windows` のもの・窓の中で解き直さない・ノードの出力をキャッシュに
//!   入れない）。リンク・先読み・C を割り切らない格子と、M/S・サイドチェーン・実物の格子の 2 つの引数で。登録した操作
//!   `audio.compress`（M18 段 2。オプト・実効値・リンク・先読み・サイドチェーン）でも同じ（参照は引数を変換した `test.dyn`）。
//!   `audio.limit`（M18 段 3。リンク 50%・先読み 2 ms。参照は `testing::limiter::reference` の系列）でも同じ。
//! - series_keeps_the_upstream_tables：上流に状態を運ぶノード（`test.iir1`）があるチェーンで、流す前に解いた表（上流の iir1 の表と
//!   `test.dyn` の表）を窓の中で解き直さない（表を解いた数が流す前後で同じ）。キャッシュの上限が小さく、全体の窓の値で
//!   窓を描く途中に表が追い出されるときも同じ（要る結果はこのストリームの表に入れて持つ。追い出された表は、次のストリームの前に
//!   呼び出し側が解き直す）。値は参照とビット一致。
//! - series_waits_for_the_table：表がキャッシュにないと流さずに `Unsupported`（`missing_port_solves` の出力の処理に表が 1 つ）、
//!   `PresolveJob` で解いたあとは流せる。
//! - nodes_without_series_refuse：系列を出さないノード（gain・`test.iir1`・何も変えない `test.dyn`・外した `test.dyn`・
//!   何も変えない `audio.compress`・利得だけの `audio.compress`）は `Unsupported`。
//! - series_estimates_count_the_node：系列の見積もり（`EstimateSpec::series_area`）は、ノードの出力のポートの見積もりより
//!   小さくなく、ノードの出力がキャッシュにあっても、ノードを描画に必要な量を数える（出力のポートの見積もりはヒットで小さくなるが、
//!   系列のストリームはノードのカーネルをいつも作る）。
//! - eq_series_like_the_reference（M18 段 5）：動くバンドのある `audio.eq` v2 の系列（動くバンド × 組の幅。値は適用している
//!   段の利得の差）が、素朴な参照 `testing::eq::reference_series` とビット一致する。L/R の幅 1（全体・L だけ・動かない
//!   バンドを混ぜる）と、M/S の幅 2 で。系列の数は操作の申告（`Op::series_layout`）と同じで、出力のチャンネルの数を超える。
//! - series_extras_like_the_parts（M18 段 5）：入力・出力の平面を添えたストリーム（`stream_node_series_with`）は、系列が添えない
//!   ストリームと、入力の平面がノードの入力（gain まで描いた値）と、出力の平面がノードの出力（全体で描いた値）とビット一致する
//!   （出力は系列と 1 回のストリーミングで描く `AudioKernel::render_lane_with_series`）。`test.dyn`・`audio.compress`・`audio.limit`・
//!   `audio.eq` v2 で、区間の組ごとに。見積もり（`series_extras`）は添えない見積もりより大きい。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;

use kura_engine::audio::stream::{AudioSink, StreamInfo, stream_windows};
use kura_engine::doc::{Graph, InputId, NodeId};
use kura_engine::ops::audio::eq::{Band, BandChannel, BandType, Dynamic, EqParams, Phase, band};
use kura_engine::render::cache::{FingerprintedInput, NodeCache, RenderOptions};
use kura_engine::render::estimate::{CacheProbe, EstimateSpec, Source};
use kura_engine::render::port::PortSide;
use kura_engine::render::presolve::PresolveJob;
use kura_engine::render::region::{Area, Spans};
use kura_engine::render::series::SeriesExtras;
use kura_engine::render::{Engine, InputValue, Plan};
use kura_engine::testgen::InputGen;
use kura_engine::value::AUDIO_CHUNK;
use kura_engine::{Digest, EngineError, Monitor, NoMonitor, Value};
use kura_test_support::testing::dynamics::{DynParams, DynStateParams, OP_ID, reference, solves};
use kura_test_support::testing::stateful::engine as stateful_engine;
use kura_test_support::testing::stateful::{Iir1Params, OP_ID as IIR_ID, solves as iir_solves};
use serde_json::json;

const C: u64 = AUDIO_CHUNK as u64;
/// 入力の長さ（4 チャンク。最後は半端）。
const FRAMES: u64 = 3 * C + 123;

fn noise(channels: u16, frames: u64, seed: u64) -> Value {
    InputGen::AudioNoise {
        rate: 8_000,
        channels,
        frames,
        seed,
    }
    .generate()
    .unwrap()
}

/// リンク 50%・先読み 37・C を割り切らない格子（3·4,096）・RMS。
fn linked() -> DynParams {
    DynParams {
        detection: kura_engine::audio::dynamics::Detection::Rms,
        rms_ms: 3.0,
        attack_ms: 1.0,
        release_ms: 60.0,
        threshold_db: -14.0,
        knee_db: 6.0,
        link: 0.5,
        lookahead: 37,
        grid: 3 * 4_096,
        makeup_db: 2.0,
        ..DynParams::of(&DynStateParams::default())
    }
}

/// M/S・サイドチェーン・格子は実物（C）。
fn mid_side() -> DynParams {
    DynParams {
        mid_side: true,
        sidechain: vec![band(BandType::LowCut, 150.0, 0.0, 0.707)],
        threshold_db: -10.0,
        attack_ms: 0.5,
        release_ms: 40.0,
        lookahead: 20,
        ..DynParams::of(&DynStateParams::default())
    }
}

/// オプト・実効値・リンク 50%・先読み 2 ms・サイドチェーンの `audio.compress`（M18 段 2）と、参照に変換した引数。
fn compress() -> (serde_json::Value, DynParams) {
    use kura_engine::ops::audio::compress::{CompressParams, Style};
    let p = CompressParams {
        style: Style::Opto,
        detection: kura_engine::audio::dynamics::Detection::Rms,
        threshold_db: -16.0,
        attack_ms: 1.0,
        release_ms: 80.0,
        lookahead_ms: 2.0,
        link: 50.0,
        sidechain: vec![band(BandType::HighShelf, 2_000.0, 4.0, 0.7)],
        mix: 90.0,
        gain_db: 1.5,
        ..CompressParams::default()
    };
    (
        serde_json::to_value(&p).unwrap(),
        DynParams::of_compress(&p, 8_000, 2),
    )
}

/// リンク 50%・先読み 2 ms・release 50 ms の `audio.limit`（M18 段 3）。
fn limit() -> kura_engine::ops::audio::limit::LimitParams {
    kura_engine::ops::audio::limit::LimitParams {
        ceiling_db: -1.0,
        input_gain_db: 0.0,
        lookahead_ms: 2.0,
        release_ms: 50.0,
        link: 50.0,
    }
}

/// 動くバンド（しきい値 −24 dB・比 4）。
fn moving(b: Band, range_db: f64, attack_ms: f64, release_ms: f64) -> Band {
    Band {
        dynamic: Some(Dynamic {
            threshold_db: -24.0,
            range_db,
            attack_ms,
            release_ms,
            ratio: 4.0,
        }),
        ..b
    }
}

/// 動くバンドのある `audio.eq` v2 の引数：`mid_side` が偽なら L/R の幅 1（全体で下げる・L だけ上げる・動かないベル）、
/// 真なら M/S の幅 2（M で下げる・全体で上げる・S の動かないシェルフ）。
fn eq_moving(mid_side: bool) -> EqParams {
    let bands = if mid_side {
        vec![
            {
                let mut b = moving(band(BandType::Bell, 900.0, 1.0, 1.2), -9.0, 1.0, 60.0);
                b.channel = BandChannel::Mid;
                b
            },
            moving(
                band(BandType::HighShelf, 2_500.0, -2.0, 0.707),
                6.0,
                0.3,
                30.0,
            ),
            {
                let mut b = band(BandType::LowShelf, 200.0, 2.0, 0.707);
                b.channel = BandChannel::Side;
                b
            },
        ]
    } else {
        vec![
            moving(band(BandType::Bell, 1_000.0, -1.0, 2.0), -9.0, 1.0, 60.0),
            band(BandType::Bell, 400.0, 3.0, 1.0),
            {
                let mut b = moving(band(BandType::LowShelf, 250.0, 0.0, 0.707), 6.0, 0.5, 40.0);
                b.channel = BandChannel::Left;
                b
            },
        ]
    };
    EqParams {
        bands,
        phase: Phase::Minimum,
        gain_db: -1.0,
    }
}

/// [`eq_moving`] の系列の並び（L/R：チャンネル × 動くバンド（全体の 1・L だけの 3）、M/S：バンド × 信号（M の 1・
/// 全体の 2））。
fn want_layout(name: &str) -> Vec<kura_engine::op::SeriesSlot> {
    use kura_engine::op::{SeriesSignal, SeriesSlot};
    let slot = |band, signal, active| SeriesSlot {
        band: Some(band),
        signal,
        active,
    };
    if name == "M/S" {
        vec![
            slot(0, SeriesSignal::Mid, true),
            slot(0, SeriesSignal::Side, false),
            slot(1, SeriesSignal::Channel(0), true),
            slot(1, SeriesSignal::Channel(1), true),
        ]
    } else {
        let channels: u16 = if name == "3 チャンネル" { 3 } else { 2 };
        (0..channels)
            .flat_map(|c| {
                [
                    slot(0, SeriesSignal::Channel(c), true),
                    slot(2, SeriesSignal::Channel(c), c == 0),
                ]
            })
            .collect()
    }
}

/// `audio.eq` v2 の入力（gain まで描いた値）に、EQ の素朴な参照を適用した系列。
fn want_eq_series(engine: &Engine, input: &Value, p: &EqParams) -> Vec<Vec<f32>> {
    let a = head(engine, input);
    kura_test_support::testing::eq::reference_series(
        p,
        &a.read_planes(0, a.frames()).unwrap(),
        8_000,
    )
    .unwrap()
}

/// 先頭の gain まで描いた値。
fn head(engine: &Engine, input: &Value) -> std::sync::Arc<kura_engine::value::Audio> {
    let mut g = Graph::new_single();
    g.push_linear("audio.gain", 1, json!({ "db": 6.0 }), 1)
        .unwrap();
    head_value(engine, input, &g)
}

/// gain → test.dyn → gain の文書（`dyn_enabled` が偽なら test.dyn を外す）。test.dyn のノードは 1 番目。
fn doc(p: &DynParams, dyn_enabled: bool) -> Graph {
    doc_with(OP_ID, serde_json::to_value(p).unwrap(), dyn_enabled)
}

/// gain → 操作 `op` → gain の文書（操作のノードは 1 番目）。
fn doc_with(op: &str, params: serde_json::Value, enabled: bool) -> Graph {
    doc_v(op, 1, params, enabled)
}

/// gain → 操作 `op` のバージョン `v` → gain の文書（操作のノードは 1 番目）。
fn doc_v(op: &str, v: u16, params: serde_json::Value, enabled: bool) -> Graph {
    let mut g = Graph::new_single();
    g.push_linear("audio.gain", 1, json!({ "db": 6.0 }), 1)
        .unwrap();
    g.push_linear(op, v, params, 2).unwrap();
    g.push_linear("audio.gain", 1, json!({ "db": -1.0 }), 3)
        .unwrap();
    g.nodes[1].enabled = enabled;
    g
}

fn compile(engine: &Engine, g: &Graph, input: &Value) -> Plan {
    engine
        .compile(g, &BTreeMap::from([(InputId(0), input.shape())]))
        .unwrap()
}

fn fin(input: &Value) -> BTreeMap<InputId, FingerprintedInput> {
    BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(input.clone(), Digest([4; 32])).unwrap(),
    )])
}

/// test.dyn の入力（先頭の gain まで描いた値）に参照を適用した系列。
fn want_series(engine: &Engine, input: &Value, p: &DynParams) -> Vec<Vec<f32>> {
    let mut g = Graph::new_single();
    g.push_linear("audio.gain", 1, json!({ "db": 6.0 }), 1)
        .unwrap();
    want_series_after(engine, input, &g, p)
}

/// test.dyn の入力（文書 `head` を全体で描いた値）に参照を適用した系列。
fn want_series_after(engine: &Engine, input: &Value, g: &Graph, p: &DynParams) -> Vec<Vec<f32>> {
    reference(p, &head_value(engine, input, g)).unwrap().1
}

/// `audio.limit` の入力（gain まで描いた値）に、リミッターの素朴な参照を適用した系列。
fn want_limit_series(
    engine: &Engine,
    input: &Value,
    p: &kura_engine::ops::audio::limit::LimitParams,
) -> Vec<Vec<f32>> {
    use kura_engine::audio::limiter::{FIX_BLOCK, FIX_PASSES};
    let mut g = Graph::new_single();
    g.push_linear("audio.gain", 1, json!({ "db": 6.0 }), 1)
        .unwrap();
    let a = head_value(engine, input, &g);
    kura_test_support::testing::limiter::reference(p, &a, FIX_BLOCK, FIX_PASSES)
        .unwrap()
        .series
}

/// 文書 `g` を全体で描いた値。
fn head_value(
    engine: &Engine,
    input: &Value,
    g: &Graph,
) -> std::sync::Arc<kura_engine::value::Audio> {
    let plan = compile(engine, g, input);
    let plain = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: input.clone(),
            source: Digest([4; 32]),
        },
    )]);
    let v = engine
        .render(&plan, &plain, &NoMonitor)
        .unwrap()
        .outputs
        .swap_remove(0)
        .value;
    let Value::Audio(a) = v else {
        panic!("音声ではありません")
    };
    a
}

/// ストリームを集める。
#[derive(Default)]
struct Collect {
    info: Option<StreamInfo>,
    windows: Vec<(u64, Vec<Vec<f32>>)>,
    finished: bool,
}

impl AudioSink for Collect {
    fn begin(&mut self, info: &StreamInfo) -> Result<(), EngineError> {
        assert!(self.info.is_none(), "begin が 2 度");
        self.info = Some(info.clone());
        Ok(())
    }

    fn feed(
        &mut self,
        start: u64,
        planes: &[&[f32]],
        _mon: &dyn Monitor,
    ) -> Result<(), EngineError> {
        self.windows
            .push((start, planes.iter().map(|p| p.to_vec()).collect()));
        Ok(())
    }

    fn finish(&mut self) -> Result<(), EngineError> {
        self.finished = true;
        Ok(())
    }
}

fn series(
    engine: &Engine,
    plan: &Plan,
    input: &Value,
    cache: &mut NodeCache,
    node: NodeId,
    spans: Option<&Spans>,
) -> Result<(Collect, u64), EngineError> {
    series_with(
        engine,
        plan,
        input,
        cache,
        node,
        spans,
        SeriesExtras::default(),
    )
}

fn series_with(
    engine: &Engine,
    plan: &Plan,
    input: &Value,
    cache: &mut NodeCache,
    node: NodeId,
    spans: Option<&Spans>,
    extras: SeriesExtras,
) -> Result<(Collect, u64), EngineError> {
    let mut sink = Collect::default();
    let stats = engine.stream_node_series_with(
        plan,
        &fin(input),
        cache,
        node,
        spans,
        extras,
        &mut sink,
        &NoMonitor,
    )?;
    assert_eq!(stats.windows, sink.windows.len() as u64, "渡した窓の数");
    Ok((sink, stats.area.presolved))
}

/// 窓の平面（チャンネル `from..` の `want.len()` 本）が `want` の同じ区間とビット一致することを確認する。
fn check_planes(name: &str, sink: &Collect, from: usize, want: &[Vec<f32>]) {
    for (s, planes) in &sink.windows {
        for (ch, w) in want.iter().enumerate() {
            let plane = &planes[from + ch];
            let w = &w[*s as usize..*s as usize + plane.len()];
            if let Some(i) = plane
                .iter()
                .zip(w)
                .position(|(x, y)| x.to_bits() != y.to_bits())
            {
                panic!(
                    "{name}：チャンネル {} のフレーム {} が違う（{} と {}）",
                    from + ch,
                    s + i as u64,
                    plane[i],
                    w[i]
                );
            }
        }
    }
}

/// ノードの出力の処理（ノード自身の表を含む）をすべて解く。
fn solve(engine: &Engine, plan: &Plan, input: &Value, cache: &mut NodeCache, node: NodeId) {
    let m = engine
        .missing_port_solves(plan, &fin(input), cache, node, PortSide::Output)
        .unwrap();
    let mut job = PresolveJob::new(m);
    let mut steps = 0;
    while !job.is_done() {
        job.step(engine, plan, &fin(input), cache, 2, &NoMonitor)
            .unwrap();
        steps += 1;
        assert!(steps < 1_000, "終わらない");
    }
}

fn spans_list() -> Vec<(&'static str, Option<Spans>)> {
    let mut two = Spans::one(5, 6);
    two.push(2 * C + 100, 3 * C + 50);
    vec![
        ("全体", None),
        (
            "チャンクの途中からまたぐ",
            Some(Spans::one(C / 2, C + C / 3)),
        ),
        ("境の 2 フレーム", Some(Spans::one(2 * C - 1, 2 * C + 1))),
        ("離れた 2 つ", Some(two)),
        (
            "最後の半端なチャンク",
            Some(Spans::one(3 * C + 7, 3 * C + 9)),
        ),
    ]
}

#[test]
fn series_stream_like_the_reference() {
    let engine = stateful_engine().unwrap();
    let input = noise(2, FRAMES, 31);
    let (cp, cd) = compress();
    for (name, g, want) in [
        (
            "リンク",
            doc(&linked(), true),
            want_series(&engine, &input, &linked()),
        ),
        (
            "M/S",
            doc(&mid_side(), true),
            want_series(&engine, &input, &mid_side()),
        ),
        (
            "audio.compress",
            doc_with("audio.compress", cp, true),
            want_series(&engine, &input, &cd),
        ),
        (
            "audio.limit",
            doc_with("audio.limit", serde_json::to_value(limit()).unwrap(), true),
            want_limit_series(&engine, &input, &limit()),
        ),
    ] {
        let plan = compile(&engine, &g, &input);
        let node = g.nodes[1].id;
        assert!(
            want.iter().flatten().any(|y| *y < -1.0),
            "{name}：圧縮が掛かっていない"
        );
        let mut cache = NodeCache::new(512 << 20);
        solve(&engine, &plan, &input, &mut cache, node);
        let fp = engine
            .port_fingerprint(&plan, &fin(&input), node, PortSide::Output)
            .unwrap();
        for (what, spans) in spans_list() {
            let (sink, presolved) =
                series(&engine, &plan, &input, &mut cache, node, spans.as_ref())
                    .unwrap_or_else(|e| panic!("{name}・{what}：{e}"));
            assert_eq!(presolved, 0, "{name}・{what}：窓の中で解き直した");
            assert!(sink.finished, "{name}・{what}：finish がない");
            let info = sink.info.as_ref().unwrap();
            assert_eq!(
                (info.rate, info.channels, info.frames),
                (8_000, want.len(), FRAMES),
                "{name}・{what}：形"
            );
            let got: Vec<(u64, u64)> = sink
                .windows
                .iter()
                .map(|(s, p)| (*s, s + p[0].len() as u64))
                .collect();
            assert_eq!(
                got,
                stream_windows(FRAMES, spans.as_ref()),
                "{name}・{what}：窓"
            );
            for (s, planes) in &sink.windows {
                for (ch, plane) in planes.iter().enumerate() {
                    let w = &want[ch][*s as usize..*s as usize + plane.len()];
                    if let Some(i) = plane
                        .iter()
                        .zip(w)
                        .position(|(x, y)| x.to_bits() != y.to_bits())
                    {
                        panic!(
                            "{name}・{what}：系列 {ch} のフレーム {} が違う（{} と {}）",
                            s + i as u64,
                            plane[i],
                            w[i]
                        );
                    }
                }
            }
            assert!(
                !cache.contains(&fp),
                "{name}・{what}：ノードの出力をキャッシュに入れた"
            );
        }
    }
}

/// 上流の表を窓の中で解き直さない（`series_keeps_the_upstream_tables`。冒頭の説明）。
#[test]
fn series_keeps_the_upstream_tables() {
    let engine = stateful_engine().unwrap();
    let input = noise(2, FRAMES, 34);
    let p = DynParams {
        threshold_db: -9.0,
        ..linked()
    };
    let iir = Iir1Params {
        b0: 0.75,
        b1: 0.125,
        a1: -0.375,
        lookahead: 3,
        link: false,
        grid: 5_000,
        wet: 1.0,
        gain_db: 0.0,
    };
    let mut head = Graph::new_single();
    head.push_linear("audio.gain", 1, json!({ "db": 6.0 }), 1)
        .unwrap();
    head.push_linear(IIR_ID, 1, serde_json::to_value(&iir).unwrap(), 2)
        .unwrap();
    let want = want_series_after(&engine, &input, &head, &p);
    assert!(
        want.iter().flatten().any(|y| *y < -1.0),
        "圧縮が掛かっていない"
    );
    let mut g = head.clone();
    g.push_linear(OP_ID, 1, serde_json::to_value(&p).unwrap(), 3)
        .unwrap();
    g.push_linear("audio.gain", 1, json!({ "db": -1.0 }), 4)
        .unwrap();
    let node = g.nodes[2].id;
    let plan = compile(&engine, &g, &input);
    // 512 MiB は窓の値も入る。3 MiB は全体の窓（1 つの窓が全体を覆い、上流のノードの値が全体の値としてキャッシュに入る。
    // 1 つ約 1.6 MiB）の値で、窓を描く途中に表が追い出される（ノード自身の表はこのストリームの表に入れてあるのでカーネルを作れる。
    // 次のストリームの前に呼び出し側が解き直す）。64 KiB は窓の値が入らない。区間だけの窓の値（部分の値）はキャッシュに入らない
    for limit in [512u64 << 20, 3 << 20, 64 << 10] {
        let mut cache = NodeCache::new(limit);
        solve(&engine, &plan, &input, &mut cache, node);
        let left = engine
            .missing_port_solves(&plan, &fin(&input), &cache, node, PortSide::Output)
            .unwrap();
        assert!(
            left.tasks.is_empty(),
            "上限 {limit}：解いた表がキャッシュにない"
        );
        for (what, spans) in spans_list() {
            // 前のストリームの窓の値で表が追い出されていれば、呼び出し側のとおり解き直してから流す
            solve(&engine, &plan, &input, &mut cache, node);
            let before = (iir_solves(&iir.state()), solves(&p.state()));
            let (sink, presolved) =
                series(&engine, &plan, &input, &mut cache, node, spans.as_ref())
                    .unwrap_or_else(|e| panic!("上限 {limit}・{what}：{e}"));
            assert_eq!(presolved, 0, "上限 {limit}・{what}：窓の中で解き直した");
            assert_eq!(
                (iir_solves(&iir.state()), solves(&p.state())),
                before,
                "上限 {limit}・{what}：表を解き直した"
            );
            for (s, planes) in &sink.windows {
                for (ch, plane) in planes.iter().enumerate() {
                    let w = &want[ch][*s as usize..*s as usize + plane.len()];
                    assert!(
                        plane.iter().zip(w).all(|(x, y)| x.to_bits() == y.to_bits()),
                        "上限 {limit}・{what}：系列 {ch} が参照と違う"
                    );
                }
            }
        }
    }
}

#[test]
fn series_waits_for_the_table() {
    let engine = stateful_engine().unwrap();
    let input = noise(2, FRAMES, 32);
    let g = doc(&linked(), true);
    let plan = compile(&engine, &g, &input);
    let node = g.nodes[1].id;
    let mut cache = NodeCache::new(512 << 20);
    let m = engine
        .missing_port_solves(&plan, &fin(&input), &cache, node, PortSide::Output)
        .unwrap();
    assert_eq!(m.tasks.len(), 1, "test.dyn の表");
    let err = series(&engine, &plan, &input, &mut cache, node, None).err();
    assert!(matches!(err, Some(EngineError::Unsupported(_))), "{err:?}");
    solve(&engine, &plan, &input, &mut cache, node);
    series(&engine, &plan, &input, &mut cache, node, None).unwrap();
}

#[test]
fn nodes_without_series_refuse() {
    let engine = stateful_engine().unwrap();
    let input = noise(2, 2 * C, 33);
    let unsupported = |g: &Graph, at: usize| {
        let plan = compile(&engine, g, &input);
        let mut cache = NodeCache::new(512 << 20);
        let node = g.nodes[at].id;
        solve(&engine, &plan, &input, &mut cache, node);
        let err = series(&engine, &plan, &input, &mut cache, node, None).err();
        let found = match &err {
            Some(EngineError::Unsupported(_)) => true,
            Some(EngineError::AtNode { source, .. }) => {
                matches!(source.as_ref(), EngineError::Unsupported(_))
            }
            _ => false,
        };
        assert!(found, "{} の {at}：{err:?}", g.nodes[at].op);
    };
    let g = doc(&linked(), true);
    unsupported(&g, 0);
    unsupported(&g, 2);
    unsupported(&doc(&linked(), false), 1);
    let identity = DynParams {
        ratio: 1.0,
        ..DynParams::of(&DynStateParams::default())
    };
    unsupported(&doc(&identity, true), 1);
    // コンプの何も変えない引数（mix 0）と利得だけ（比 1）は表を持たず、系列を出さない
    unsupported(&doc_with("audio.compress", json!({ "mix": 0 }), true), 1);
    unsupported(
        &doc_with("audio.compress", json!({ "ratio": 1, "gainDb": -2 }), true),
        1,
    );
    let mut iir = Graph::new_single();
    iir.push_linear(
        kura_test_support::testing::stateful::OP_ID,
        1,
        json!({ "b0": 0.3, "b1": 0.2, "a1": -0.6, "lookahead": 0, "link": false, "grid": C, "wet": 1.0, "gainDb": 0.0 }),
        1,
    )
    .unwrap();
    unsupported(&iir, 0);
}

#[test]
fn series_estimates_count_the_node() {
    let engine = stateful_engine().unwrap();
    let input = noise(2, FRAMES, 34);
    let g = doc(&linked(), true);
    let plan = compile(&engine, &g, &input);
    let node = g.nodes[1].id;
    let area = Area::span(C / 2, C + 10);
    let spec = || EstimateSpec::new(2).all_inputs(&plan, Source::Held);
    let port = engine
        .estimate(
            &plan,
            &spec().port_area(
                plan.node_port(node, PortSide::Output).unwrap(),
                area.clone(),
            ),
            None,
        )
        .unwrap();
    let est = engine
        .estimate(&plan, &spec().series_area(node, area.clone()), None)
        .unwrap();
    assert!(est.peak >= port.peak, "{} < {}", est.peak, port.peak);
    // ノードの出力がキャッシュにあっても、系列の見積もりはノードを描画に必要な量を数える
    let mut cache = NodeCache::new(512 << 20);
    let inputs = fin(&input);
    engine
        .render_cached(
            &plan,
            &inputs,
            &mut cache,
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap();
    let probe = || CacheProbe {
        inputs: &inputs,
        cache: &cache,
    };
    let port_hit = engine
        .estimate(
            &plan,
            &spec().port_area(
                plan.node_port(node, PortSide::Output).unwrap(),
                area.clone(),
            ),
            Some(probe()),
        )
        .unwrap();
    let hit = engine
        .estimate(&plan, &spec().series_area(node, area), Some(probe()))
        .unwrap();
    assert!(
        hit.peak > port_hit.peak,
        "{} と {}",
        hit.peak,
        port_hit.peak
    );
}

#[test]
fn eq_series_like_the_reference() {
    let engine = stateful_engine().unwrap();
    let stereo = noise(2, FRAMES, 35);
    let three = noise(3, FRAMES, 37);
    for (name, p, input) in [
        ("L/R", eq_moving(false), &stereo),
        ("M/S", eq_moving(true), &stereo),
        ("3 チャンネル", eq_moving(false), &three),
    ] {
        let input = input.clone();
        let want = want_eq_series(&engine, &input, &p);
        // 動くバンド 2 つ × チャンネルか信号（2・3）。出力のチャンネルの数を超える
        let channels = if name == "3 チャンネル" { 3 } else { 2 };
        assert_eq!(want.len(), 2 * channels, "{name}：系列の数");
        assert!(
            want.iter().flatten().any(|y| *y < -1.0) && want.iter().flatten().any(|y| *y > 1.0),
            "{name}：下げる・上げるの両方に動いていない"
        );
        let g = doc_v("audio.eq", 2, serde_json::to_value(&p).unwrap(), true);
        let plan = compile(&engine, &g, &input);
        let node = g.nodes[1].id;
        // 並び（`Engine::series_layout`）：数が同じで、掛からない枠はいつも 0、掛かる枠は動く
        let layout = engine.series_layout(&plan, node).unwrap();
        assert_eq!(layout, want_layout(name), "{name}：系列の並び");
        for (slot, w) in layout.iter().zip(&want) {
            assert_eq!(
                w.iter().any(|y| *y != 0.0),
                slot.active,
                "{name}：{slot:?} の動き"
            );
        }
        let mut cache = NodeCache::new(512 << 20);
        solve(&engine, &plan, &input, &mut cache, node);
        for (what, spans) in spans_list() {
            let (sink, presolved) =
                series(&engine, &plan, &input, &mut cache, node, spans.as_ref())
                    .unwrap_or_else(|e| panic!("{name}・{what}：{e}"));
            assert_eq!(presolved, 0, "{name}・{what}：窓の中で解き直した");
            assert_eq!(
                sink.info.as_ref().map(|i| i.channels),
                Some(want.len()),
                "{name}・{what}：系列の数"
            );
            check_planes(&format!("{name}・{what}"), &sink, 0, &want);
        }
    }
    // 動くバンドのない v2 は系列を出さない
    let still = EqParams {
        bands: vec![band(BandType::Bell, 1_000.0, -3.0, 1.0)],
        phase: Phase::Minimum,
        gain_db: 0.0,
    };
    let g = doc_v("audio.eq", 2, serde_json::to_value(&still).unwrap(), true);
    let plan = compile(&engine, &g, &stereo);
    let mut cache = NodeCache::new(512 << 20);
    let node = g.nodes[1].id;
    solve(&engine, &plan, &stereo, &mut cache, node);
    let err = series(&engine, &plan, &stereo, &mut cache, node, None).err();
    assert!(
        matches!(&err, Some(EngineError::AtNode { source, .. }) if matches!(source.as_ref(), EngineError::Unsupported(_))),
        "{err:?}"
    );
}

#[test]
fn series_extras_like_the_parts() {
    let engine = stateful_engine().unwrap();
    let input = noise(2, FRAMES, 36);
    let (cp, _) = compress();
    for (name, op, v, params) in [
        (
            "test.dyn",
            OP_ID,
            1,
            serde_json::to_value(linked()).unwrap(),
        ),
        (
            "M/S の test.dyn",
            OP_ID,
            1,
            serde_json::to_value(mid_side()).unwrap(),
        ),
        ("audio.compress", "audio.compress", 1, cp),
        (
            "audio.limit",
            "audio.limit",
            1,
            serde_json::to_value(limit()).unwrap(),
        ),
        (
            "audio.eq v2",
            "audio.eq",
            2,
            serde_json::to_value(eq_moving(true)).unwrap(),
        ),
    ] {
        let g = doc_v(op, v, params.clone(), true);
        let plan = compile(&engine, &g, &input);
        let node = g.nodes[1].id;
        let layout = engine.series_layout(&plan, node).unwrap();
        // ノードの入力（gain まで）と出力（gain → 操作を全体で描いた値）
        let a = head(&engine, &input);
        let want_in = a.read_planes(0, a.frames()).unwrap();
        let mut upto = Graph::new_single();
        upto.push_linear("audio.gain", 1, json!({ "db": 6.0 }), 1)
            .unwrap();
        upto.push_linear(op, v, params, 2).unwrap();
        let o = head_value(&engine, &input, &upto);
        let want_out = o.read_planes(0, o.frames()).unwrap();
        let mut cache = NodeCache::new(512 << 20);
        solve(&engine, &plan, &input, &mut cache, node);
        for (what, spans) in spans_list() {
            let (plain, _) = series(&engine, &plan, &input, &mut cache, node, spans.as_ref())
                .unwrap_or_else(|e| panic!("{name}・{what}：{e}"));
            let count = plain.info.as_ref().unwrap().channels;
            assert_eq!(count, layout.len(), "{name}・{what}：申告した並びの数");
            let mut want_series: Vec<Vec<f32>> = vec![vec![0.0; FRAMES as usize]; count];
            for (s, planes) in &plain.windows {
                for (ch, p) in planes.iter().enumerate() {
                    want_series[ch][*s as usize..*s as usize + p.len()].copy_from_slice(p);
                }
            }
            for extras in [
                SeriesExtras {
                    input: true,
                    output: true,
                },
                SeriesExtras {
                    input: false,
                    output: true,
                },
                SeriesExtras {
                    input: true,
                    output: false,
                },
            ] {
                let (sink, presolved) = series_with(
                    &engine,
                    &plan,
                    &input,
                    &mut cache,
                    node,
                    spans.as_ref(),
                    extras,
                )
                .unwrap_or_else(|e| panic!("{name}・{what}・{extras:?}：{e}"));
                assert_eq!(presolved, 0, "{name}・{what}：窓の中で解き直した");
                let label = format!("{name}・{what}・{extras:?}");
                let n_in = if extras.input { 2 } else { 0 };
                let n_out = if extras.output { 2 } else { 0 };
                assert_eq!(
                    sink.info.as_ref().map(|i| i.channels),
                    Some(count + n_in + n_out),
                    "{label}：チャンネルの数"
                );
                assert_eq!(
                    sink.windows.iter().map(|w| w.0).collect::<Vec<_>>(),
                    plain.windows.iter().map(|w| w.0).collect::<Vec<_>>(),
                    "{label}：窓"
                );
                check_planes(&label, &sink, 0, &want_series);
                if extras.input {
                    check_planes(&label, &sink, count, &want_in);
                }
                if extras.output {
                    check_planes(&label, &sink, count + n_in, &want_out);
                }
            }
        }
        // 見積もりは添える平面の範囲だけ大きい
        let area = Area::span(C / 2, 2 * C + 10);
        let spec = || EstimateSpec::new(2).all_inputs(&plan, Source::Held);
        let bare = engine
            .estimate(&plan, &spec().series_area(node, area.clone()), None)
            .unwrap();
        let with = engine
            .estimate(
                &plan,
                &spec()
                    .series_area(node, area.clone())
                    .series_extras(SeriesExtras {
                        input: true,
                        output: true,
                    }),
                None,
            )
            .unwrap();
        assert!(
            with.peak > bare.peak,
            "{name}：{} と {}",
            with.peak,
            bare.peak
        );
    }
}
