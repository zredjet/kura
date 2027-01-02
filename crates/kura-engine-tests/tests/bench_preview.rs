//! 段 10 のプレビューのレベルのベンチ（NFR-11。docs/editing.md §16）。ふだんは回さない：
//! `cargo test --release -p kura-engine-tests --test suite bench_preview:: -- --ignored --nocapture --test-threads 1`
//!
//! 判定の条件（ADR-154 (1)(c)）：プレビューのプールを 3 スレッドにして計測し、4・16 スレッドも記録する。「エンジンの中」は
//! 編集（文書）を受けてから、プレビューの値と変わったタイルの一覧ができるまで：compile → plan_level → render_cached
//! （ダイジェストなし。結果の `changed` が変わったタイル）。毎回、前の文書でキャッシュを温めてから（測らない）、引数を 1 つ
//! 変えた文書を描く（変えたノードから後ろを描く）。時間は表に出すだけで、assert するのは正しさだけ（E30）。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::disallowed_methods
)]

use std::collections::BTreeMap;
use std::time::Instant;

use kura_engine::doc::{Graph, InputId};
use kura_engine::render::cache::{FingerprintedInput, NodeCache, RenderOptions};
use kura_engine::render::preview::downscale;
use kura_engine::render::{Engine, InputValue};
use kura_engine::testgen::InputGen;
use kura_engine::value::PixelFormat;
use kura_engine::{Digest, NoMonitor, Value};
use kura_test_support::testing::bench::{
    PHOTO_H, PHOTO_W, Stats, WARMUP, measure, pen, photo, walk_stroke,
};
use serde_json::json;

fn clock() -> impl Fn() -> u64 {
    let start = Instant::now();
    move || start.elapsed().as_nanos() as u64
}

fn ms(ns: u64) -> f64 {
    ns as f64 / 1e6
}

fn row(label: &str, s: &Stats) {
    eprintln!(
        "| {label} | {:.2} | {} | {:.2} | {} |",
        ms(s.p50),
        s.p95.map_or("-".to_string(), |v| format!("{:.2}", ms(v))),
        ms(s.max),
        s.n
    );
}

fn pool(n: usize) -> rayon::ThreadPool {
    rayon::ThreadPoolBuilder::new()
        .num_threads(n)
        .build()
        .unwrap()
}

/// 測る回数（慣らしのあと）。
const RUNS: usize = 30;

fn chain(ops: &[(&str, serde_json::Value)]) -> Graph {
    let mut g = Graph::new_single();
    for (i, (op, p)) in ops.iter().enumerate() {
        g.push_linear(op, 1, p.clone(), i as u64 + 1).unwrap();
    }
    g
}

/// 1 回分：前の文書 `before` でキャッシュを温め（測らない）、`after` をレベル `level` で描く時間（compile → plan_level →
/// render_cached）。返すのは時間と出力の値。`min_hits` はヒットするはずのノードの数の下限（上流が温まっていることの確認）。
fn once(
    engine: &Engine,
    inputs: &BTreeMap<InputId, FingerprintedInput>,
    before: &Graph,
    after: &Graph,
    level: u8,
    min_hits: u64,
    clock: &dyn Fn() -> u64,
) -> (u64, Value) {
    let shapes: BTreeMap<InputId, _> = inputs.iter().map(|(k, v)| (*k, v.value.shape())).collect();
    let opts = RenderOptions::default();
    let mut cache = NodeCache::new(4 << 30);
    let plan = engine.compile(before, &shapes).unwrap();
    let lp = engine.plan_level(&plan, level).unwrap();
    assert_eq!(lp.plan.level(), level, "{:?}", lp.fallback);
    engine
        .render_cached(&lp.plan, inputs, &mut cache, &opts, &NoMonitor)
        .unwrap();
    let start = clock();
    let plan = engine.compile(after, &shapes).unwrap();
    let lp = engine.plan_level(&plan, level).unwrap();
    let r = engine
        .render_cached(&lp.plan, inputs, &mut cache, &opts, &NoMonitor)
        .unwrap();
    let end = clock();
    let total_nodes = lp.plan.node_ids().len() as u64;
    if level > 0 && min_hits > 0 {
        assert!(r.stats.hits >= 1, "上流がヒットしていません");
        assert!(
            r.stats.misses <= total_nodes.saturating_sub(min_hits),
            "上流が描き直されています: misses={} total={} min_hits={}",
            r.stats.misses,
            total_nodes,
            min_hits
        );
    } else {
        assert!(r.stats.hits >= min_hits, "上流がヒットしていません");
    }
    assert!(r.outputs[0].digest.is_none());
    (end - start, r.outputs[0].value.clone())
}

/// NFR-11 の写真の経路：24MP（testgen の Photo）のチェーン（切り抜き → 90° 回転 → Lanczos → キャンバス → 形式の変換）で、
/// レベル 2（1/4）とレベル 1（1/2）で、1 つの操作の引数を変えて描き直す時間（3・4・16 スレッド）。
#[test]
#[ignore]
fn bench_photo_param_change() {
    let engine = Engine::new().unwrap();
    let input = photo(1).generate().unwrap();
    let inputs = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(input.clone(), Digest::default()).unwrap(),
    )]);
    let crop = |x: i64| {
        (
            "image.crop",
            json!({"rect": {"x": x, "y": 80, "w": 5600, "h": 3800}}),
        )
    };
    let rot = |t: &str| ("image.rotate90", json!({ "turn": t }));
    let resize = |w: u32| {
        (
            "image.resize",
            json!({"width": {"px": w}, "height": "auto", "filter": "lanczos3"}),
        )
    };
    let canvas = |x: i64| {
        (
            "image.canvas",
            json!({"rect": {"x": x, "y": -50, "w": 3100, "h": 4521}, "fill": [255, 255, 255, 255]}),
        )
    };
    let convert = |f: &str| {
        (
            "image.convert",
            json!({"format": f, "colors": 256, "dither": "none", "matte": [255, 255, 255]}),
        )
    };
    let doc = |i: usize, alt: bool| {
        chain(&[
            crop(if i == 0 && alt { 104 } else { 100 }),
            rot(if i == 1 && alt { "ccw" } else { "cw" }),
            resize(if i == 2 && alt { 2990 } else { 3000 }),
            canvas(if i == 3 && alt { -46 } else { -50 }),
            convert(if i == 4 && alt { "rgba8" } else { "gray8" }),
        ])
    };
    let names = ["crop", "rotate90", "resize(lanczos)", "canvas", "convert"];
    eprintln!("load average: {}", load());
    eprintln!("| レベル・操作・スレッド | p50 ms | p95 ms | 最大 ms | 回数 |");
    eprintln!("|---|---|---|---|---|");
    for level in [2u8, 1] {
        for threads in [3, 4, 16] {
            let p = pool(threads);
            for (i, name) in names.iter().enumerate() {
                let clock = clock();
                let mut samples = Vec::with_capacity(RUNS);
                let mut last: Option<Value> = None;
                for run in 0..WARMUP + RUNS {
                    let alt = run % 2 == 1;
                    let (ns, v) = p.install(|| {
                        once(
                            &engine,
                            &inputs,
                            &doc(i, !alt),
                            &doc(i, alt),
                            level,
                            i as u64 + 1,
                            &clock,
                        )
                    });
                    if run >= WARMUP {
                        samples.push(ns);
                    }
                    // 同じ文書は同じ値（決定的）
                    if run >= 2 && run % 2 == 0 {
                        assert_eq!(
                            last.as_ref().map(|l| l.digest().unwrap()),
                            Some(v.digest().unwrap())
                        );
                    }
                    if run % 2 == 0 {
                        last = Some(v);
                    }
                }
                let s = Stats::from_samples(samples).unwrap();
                row(&format!("レベル {level}・{name}・{threads}"), &s);
            }
        }
    }
}

/// M19 段 1 の調整のチェーン（NFR-11）：24MP の写真（8 ビット、または先頭で Rgb16 に変換した 16 ビット）に、露出 → トーン →
/// レベル → カーブ → ポスタリゼーションをつなぎ、1 つの調整の引数を変えてレベル 2・1・0 で描き直す時間（3・4・16 スレッド）。
/// 16 ビットは表（65,536 の項目）を作る時間を含む。
#[test]
#[ignore]
fn bench_adjust_param_change() {
    let engine = Engine::new().unwrap();
    let input = photo(1).generate().unwrap();
    let inputs = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(input.clone(), Digest::default()).unwrap(),
    )]);
    let doc = |sixteen: bool, i: usize, alt: bool| {
        let a = |k: usize| i == k && alt;
        let mut ops = Vec::new();
        if sixteen {
            ops.push((
                "image.convert",
                json!({"format": "rgb16", "colors": 256, "dither": "none", "matte": [255, 255, 255]}),
            ));
        }
        ops.push((
            "adjust.exposure",
            json!({ "ev": if a(0) { 0.55 } else { 0.5 } }),
        ));
        ops.push((
            "adjust.tone",
            json!({ "contrast": if a(1) { 21 } else { 20 }, "shadows": 30, "highlights": -25 }),
        ));
        ops.push((
            "adjust.levels",
            json!({ "master": { "inBlack": if a(2) { 0.06 } else { 0.05 }, "gamma": 1.2 },
                    "red": { "outWhite": 0.95 } }),
        ));
        ops.push((
            "adjust.curves",
            json!({ "master": [[0.0, 0.0], [0.3, if a(3) { 0.27 } else { 0.25 }], [0.7, 0.78], [1.0, 1.0]] }),
        ));
        ops.push((
            "adjust.posterize",
            json!({ "levels": if a(4) { 9 } else { 8 } }),
        ));
        chain(&ops)
    };
    let names = ["exposure", "tone", "levels", "curves", "posterize"];
    eprintln!("load average: {}", load());
    eprintln!("| 深さ・レベル・操作・スレッド | p50 ms | p95 ms | 最大 ms | 回数 |");
    eprintln!("|---|---|---|---|---|");
    for sixteen in [false, true] {
        let depth = if sixteen { "16 bit" } else { "8 bit" };
        let head = u64::from(sixteen);
        for level in [2u8, 1, 0] {
            for threads in [3, 4, 16] {
                let p = pool(threads);
                for (i, name) in names.iter().enumerate() {
                    let clock = clock();
                    let mut samples = Vec::with_capacity(RUNS);
                    let runs = if level == 0 { 10 } else { RUNS };
                    for run in 0..WARMUP + runs {
                        let alt = run % 2 == 1;
                        let (ns, _) = p.install(|| {
                            once(
                                &engine,
                                &inputs,
                                &doc(sixteen, i, !alt),
                                &doc(sixteen, i, alt),
                                level,
                                // レベル 1・2 は縮めた入力のノードもヒットする
                                head + i as u64 + u64::from(level > 0),
                                &clock,
                            )
                        });
                        if run >= WARMUP {
                            samples.push(ns);
                        }
                    }
                    let s = Stats::from_samples(samples).unwrap();
                    row(&format!("{depth}・レベル {level}・{name}・{threads}"), &s);
                }
            }
        }
    }
}

/// M19 段 2 の色の調整を重ねたチェーン（NFR-11。docs/editing.md §19.9 の典型のチェーンのうち段 2 までにある操作）：24MP の写真（8 ビット、
/// または先頭で Rgb16 に変換した 16 ビット）に、露出 → トーン → カーブ → ホワイトバランス → 色相彩度明度 → 自然な彩度 →
/// カラーバランス → チャンネルミキサーをつなぎ、1 つの調整の引数を変えてレベル 2・1 で描き直す時間（3・4・16 スレッド）。
#[test]
#[ignore]
fn bench_color_param_change() {
    let engine = Engine::new().unwrap();
    let input = photo(1).generate().unwrap();
    let inputs = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(input.clone(), Digest::default()).unwrap(),
    )]);
    let doc = |sixteen: bool, i: usize, alt: bool| {
        let a = |k: usize| i == k && alt;
        let mut ops = Vec::new();
        if sixteen {
            ops.push((
                "image.convert",
                json!({"format": "rgb16", "colors": 256, "dither": "none", "matte": [255, 255, 255]}),
            ));
        }
        ops.push((
            "adjust.exposure",
            json!({ "ev": if a(0) { 0.35 } else { 0.3 } }),
        ));
        ops.push((
            "adjust.tone",
            json!({ "contrast": if a(1) { 16 } else { 15 }, "shadows": 25, "highlights": -20 }),
        ));
        ops.push((
            "adjust.curves",
            json!({ "master": [[0.0, 0.0], [0.3, if a(2) { 0.27 } else { 0.25 }], [0.7, 0.78], [1.0, 1.0]] }),
        ));
        ops.push((
            "adjust.white_balance",
            json!({ "temperature": if a(3) { 13 } else { 12 }, "tint": -5 }),
        ));
        ops.push((
            "adjust.hsl",
            json!({ "hue": if a(4) { 6 } else { 5 }, "saturation": 10, "lightness": 3 }),
        ));
        ops.push((
            "adjust.vibrance",
            json!({ "vibrance": if a(5) { 31 } else { 30 }, "saturation": 5 }),
        ));
        ops.push((
            "adjust.color_balance",
            json!({ "shadowsCyanRed": if a(6) { -11 } else { -10 }, "highlightsYellowBlue": -8 }),
        ));
        ops.push((
            "adjust.channel_mixer",
            json!({ "red": { "r": if a(7) { 96 } else { 95 }, "g": 5, "b": 0, "constant": 0 } }),
        ));
        chain(&ops)
    };
    let names = [
        "exposure",
        "tone",
        "curves",
        "white_balance",
        "hsl",
        "vibrance",
        "color_balance",
        "channel_mixer",
    ];
    eprintln!("load average: {}", load());
    eprintln!("| 深さ・レベル・操作・スレッド | p50 ms | p95 ms | 最大 ms | 回数 |");
    eprintln!("|---|---|---|---|---|");
    for sixteen in [false, true] {
        let depth = if sixteen { "16 bit" } else { "8 bit" };
        let head = u64::from(sixteen);
        for level in [2u8, 1] {
            for threads in [3, 4, 16] {
                let p = pool(threads);
                for (i, name) in names.iter().enumerate() {
                    let clock = clock();
                    let mut samples = Vec::with_capacity(RUNS);
                    for run in 0..WARMUP + RUNS {
                        let alt = run % 2 == 1;
                        let (ns, _) = p.install(|| {
                            once(
                                &engine,
                                &inputs,
                                &doc(sixteen, i, !alt),
                                &doc(sixteen, i, alt),
                                level,
                                // 縮めた入力のノードもヒットする
                                head + i as u64 + 1,
                                &clock,
                            )
                        });
                        if run >= WARMUP {
                            samples.push(ns);
                        }
                    }
                    let s = Stats::from_samples(samples).unwrap();
                    row(&format!("{depth}・レベル {level}・{name}・{threads}"), &s);
                }
            }
        }
    }
}

/// 引数の 2 つの値（偽・真）の文書を作る。
type DocFn = Box<dyn Fn(bool) -> Graph>;

/// 2048² のドット絵のレベル 0（等倍）：palette.replace・convert（Indexed8 へ）・canvas・最近傍の ×2・trim・split の引数を変えて
/// 描き直す時間（3・4・16 スレッド）。
#[test]
#[ignore]
fn bench_pixel_art_level0() {
    let engine = Engine::new().unwrap();
    let rgba = InputGen::PixelSprite {
        w: 2048,
        h: 2048,
        fmt: PixelFormat::Rgba8,
        seed: 7,
    }
    .generate()
    .unwrap();
    let indexed = InputGen::PixelSprite {
        w: 2048,
        h: 2048,
        fmt: PixelFormat::Indexed8,
        seed: 7,
    }
    .generate()
    .unwrap();
    let grid =
        |c: u32| json!({"cellW": c, "cellH": c, "offsetX": 0, "offsetY": 0, "gapX": 0, "gapY": 0});
    let cases: Vec<(&str, &Value, DocFn)> = vec![
        (
            "palette.replace",
            &indexed,
            Box::new(|alt| {
                let c = if alt {
                    [10, 200, 30, 255]
                } else {
                    [200, 10, 30, 255]
                };
                chain(&[(
                    "palette.replace",
                    json!({"entries": [{"index": 1, "color": c}, {"index": 2, "color": [0, 0, 0, 0]}]}),
                )])
            }),
        ),
        (
            "convert(indexed8)",
            &rgba,
            Box::new(|alt| {
                chain(&[(
                    "image.convert",
                    json!({"format": "indexed8", "colors": if alt { 15 } else { 16 }, "dither": "none", "matte": [255, 255, 255]}),
                )])
            }),
        ),
        (
            "canvas",
            &rgba,
            Box::new(|alt| {
                chain(&[(
                    "image.canvas",
                    json!({"rect": {"x": if alt { 4 } else { 0 }, "y": 0, "w": 2100, "h": 2100}, "fill": null}),
                )])
            }),
        ),
        (
            "resize(nearest ×2)",
            &rgba,
            Box::new(|alt| {
                chain(&[(
                    "image.resize",
                    json!({"width": {"px": if alt { 4092 } else { 4096 }}, "height": "auto", "filter": "nearest"}),
                )])
            }),
        ),
        (
            "trim_alpha",
            &rgba,
            Box::new(|alt| {
                chain(&[(
                    "image.trim_alpha",
                    json!({"threshold": if alt { 1 } else { 0 }, "mode": "union"}),
                )])
            }),
        ),
        (
            "split_grid",
            &rgba,
            Box::new(move |alt| {
                chain(&[(
                    "sprite.split_grid",
                    json!({"grid": grid(if alt { 128 } else { 64 }), "durationMs": 100, "skipEmpty": false}),
                )])
            }),
        ),
    ];
    eprintln!("load average: {}", load());
    eprintln!("| 操作・スレッド（レベル 0・2048²） | p50 ms | p95 ms | 最大 ms | 回数 |");
    eprintln!("|---|---|---|---|---|");
    for threads in [3, 4, 16] {
        let p = pool(threads);
        for (name, input, doc) in &cases {
            let inputs = BTreeMap::from([(
                InputId(0),
                FingerprintedInput::new((*input).clone(), Digest::default()).unwrap(),
            )]);
            let clock = clock();
            let mut samples = Vec::with_capacity(RUNS);
            for run in 0..WARMUP + RUNS {
                let alt = run % 2 == 1;
                let (before, after) = (doc(!alt), doc(alt));
                let (ns, _) = p.install(|| once(&engine, &inputs, &before, &after, 0, 0, &clock));
                if run >= WARMUP {
                    samples.push(ns);
                }
            }
            let s = Stats::from_samples(samples).unwrap();
            row(&format!("{name}・{threads}"), &s);
        }
    }
    // 正しさ：レベル 0 のキャッシュの経路は、キャッシュなしの経路と同じ値
    for (_, input, doc) in &cases {
        let g = doc(false);
        let shapes = BTreeMap::from([(InputId(0), input.shape())]);
        let plan = engine.compile(&g, &shapes).unwrap();
        let want = engine
            .render(
                &plan,
                &BTreeMap::from([(
                    InputId(0),
                    InputValue {
                        value: (*input).clone(),
                        source: Digest::default(),
                    },
                )]),
                &NoMonitor,
            )
            .unwrap();
        let inputs = BTreeMap::from([(
            InputId(0),
            FingerprintedInput::new((*input).clone(), Digest::default()).unwrap(),
        )]);
        let mut cache = NodeCache::new(1 << 30);
        let got = engine
            .render_cached(
                &plan,
                &inputs,
                &mut cache,
                &RenderOptions::default(),
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(
            got.outputs[0].value.digest().unwrap(),
            want.outputs[0].digest
        );
    }
}

/// 継ぎ目の縮小：24MP をレベル 1〜3 に縮める時間（全体）と、24MP にブラシを描いてからレベル 2 で描くチェーン（描画 → 反転）でストローク 1 本（500 点・
/// 8px）を足したときの時間（描画は差分の適用、継ぎ目の縮小は変わったタイルだけ。`CacheStats::rescaled`）。3・4・16 スレッド。
#[test]
#[ignore]
fn bench_seam_downscale_and_stroke() {
    let engine = Engine::new().unwrap();
    let input = photo(1).generate().unwrap();
    let Value::Image(img) = &input else {
        panic!("画像ではありません");
    };
    let inputs = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(input.clone(), Digest::default()).unwrap(),
    )]);
    let shapes = BTreeMap::from([(InputId(0), input.shape())]);
    eprintln!("load average: {}", load());
    eprintln!("| 場合・スレッド | p50 ms | p95 ms | 最大 ms | 回数 |");
    eprintln!("|---|---|---|---|---|");
    for threads in [3, 4, 16] {
        let p = pool(threads);
        for level in 1..=3u8 {
            let clock = clock();
            let s = p.install(|| {
                measure(&clock, WARMUP, RUNS, |_| {
                    downscale(&img.px, level, &NoMonitor, None)
                })
                .unwrap()
            });
            row(&format!("24MP をレベル {level} に縮める・{threads}"), &s);
        }
        // ブラシを足していく（毎回 1 本）。キャッシュは使い続ける（エディタと同じ）
        let mut actions = Vec::new();
        let mut cache = NodeCache::new(4 << 30);
        let mut samples = Vec::with_capacity(RUNS);
        let clock = clock();
        let mut rescaled = 0;
        for run in 0..WARMUP + RUNS {
            let pts = walk_stroke(run as u64, 500, PHOTO_W, PHOTO_H, 8);
            actions.push(pen(pts, 8, false, [250, 20, 20, 255]));
            let g = chain(&[
                ("paint.actions", json!({ "actions": actions })),
                ("image.flip", json!({"axis": "horizontal"})),
            ]);
            let (ns, r) = p.install(|| {
                let start = clock();
                let plan = engine.compile(&g, &shapes).unwrap();
                let lp = engine.plan_level(&plan, 2).unwrap();
                let r = engine
                    .render_cached(
                        &lp.plan,
                        &inputs,
                        &mut cache,
                        &RenderOptions::default(),
                        &NoMonitor,
                    )
                    .unwrap();
                (clock() - start, r)
            });
            if run >= WARMUP {
                samples.push(ns);
                rescaled += r.stats.rescaled;
            }
        }
        assert_eq!(
            rescaled, RUNS as u64,
            "継ぎ目の縮小が変わったタイルだけになっていません"
        );
        let s = Stats::from_samples(samples).unwrap();
        row(
            &format!("24MP の描画にストローク 1 本（レベル 2・compile 込み）・{threads}"),
            &s,
        );
    }
}

/// M19 段 3 の効果単体（NFR-11・docs/editing.md §19.9）：24MP の写真（8 ビット・16 ビット、ぼかし σ=250 は Rgba8 も）
/// に効果 4 操作を単体で適用し、引数を変えてレベル 2（とレベル 1）で描き直す時間（3・4・16 スレッド）。
#[test]
#[ignore]
fn bench_filter_effects() {
    let engine = Engine::new().unwrap();
    let input = photo(1).generate().unwrap();
    let inputs = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(input.clone(), Digest::default()).unwrap(),
    )]);

    #[derive(Clone, Copy)]
    enum Kind {
        Rgb8,
        Rgb16,
        Rgba8,
    }
    impl Kind {
        fn label(self) -> &'static str {
            match self {
                Self::Rgb8 => "8 bit",
                Self::Rgb16 => "16 bit",
                Self::Rgba8 => "rgba8",
            }
        }
        fn prefix(self) -> Option<(&'static str, serde_json::Value)> {
            match self {
                Self::Rgb8 => None,
                Self::Rgb16 => Some((
                    "image.convert",
                    json!({"format": "rgb16", "colors": 256, "dither": "none", "matte": [255, 255, 255]}),
                )),
                Self::Rgba8 => Some((
                    "image.convert",
                    json!({"format": "rgba8", "colors": 256, "dither": "none", "matte": [255, 255, 255]}),
                )),
            }
        }
    }

    let make_doc = |kind: Kind, op: &str, p: serde_json::Value| {
        let mut ops = Vec::new();
        if let Some(pre) = kind.prefix() {
            ops.push(pre);
        }
        ops.push((op, p));
        chain(&ops)
    };

    let cases: Vec<(&str, Kind, &str, serde_json::Value, serde_json::Value)> = vec![
        (
            "blur σ=2",
            Kind::Rgb8,
            "filter.gaussian_blur",
            json!({"radius": 2.0}),
            json!({"radius": 2.1}),
        ),
        (
            "blur σ=2",
            Kind::Rgb16,
            "filter.gaussian_blur",
            json!({"radius": 2.0}),
            json!({"radius": 2.1}),
        ),
        (
            "blur σ=50",
            Kind::Rgb8,
            "filter.gaussian_blur",
            json!({"radius": 50.0}),
            json!({"radius": 50.5}),
        ),
        (
            "blur σ=50",
            Kind::Rgb16,
            "filter.gaussian_blur",
            json!({"radius": 50.0}),
            json!({"radius": 50.5}),
        ),
        (
            "blur σ=250",
            Kind::Rgb8,
            "filter.gaussian_blur",
            json!({"radius": 250.0}),
            json!({"radius": 249.5}),
        ),
        (
            "blur σ=250",
            Kind::Rgb16,
            "filter.gaussian_blur",
            json!({"radius": 250.0}),
            json!({"radius": 249.5}),
        ),
        (
            "blur σ=250",
            Kind::Rgba8,
            "filter.gaussian_blur",
            json!({"radius": 250.0}),
            json!({"radius": 249.5}),
        ),
        (
            "unsharp r=1",
            Kind::Rgb8,
            "filter.unsharp_mask",
            json!({"amount": 100.0, "radius": 1.0, "threshold": 0}),
            json!({"amount": 105.0, "radius": 1.0, "threshold": 0}),
        ),
        (
            "unsharp r=1",
            Kind::Rgb16,
            "filter.unsharp_mask",
            json!({"amount": 100.0, "radius": 1.0, "threshold": 0}),
            json!({"amount": 105.0, "radius": 1.0, "threshold": 0}),
        ),
        (
            "unsharp r=20",
            Kind::Rgb8,
            "filter.unsharp_mask",
            json!({"amount": 120.0, "radius": 20.0, "threshold": 4}),
            json!({"amount": 125.0, "radius": 20.0, "threshold": 4}),
        ),
        (
            "unsharp r=20",
            Kind::Rgb16,
            "filter.unsharp_mask",
            json!({"amount": 120.0, "radius": 20.0, "threshold": 4}),
            json!({"amount": 125.0, "radius": 20.0, "threshold": 4}),
        ),
        (
            "unsharp r=250",
            Kind::Rgb8,
            "filter.unsharp_mask",
            json!({"amount": 120.0, "radius": 250.0, "threshold": 0}),
            json!({"amount": 125.0, "radius": 250.0, "threshold": 0}),
        ),
        (
            "unsharp r=250",
            Kind::Rgb16,
            "filter.unsharp_mask",
            json!({"amount": 120.0, "radius": 250.0, "threshold": 0}),
            json!({"amount": 125.0, "radius": 250.0, "threshold": 0}),
        ),
        (
            "vignette r=0",
            Kind::Rgb8,
            "filter.vignette",
            json!({"amount": -50.0, "midpoint": 50.0, "roundness": 0.0, "feather": 50.0}),
            json!({"amount": -52.0, "midpoint": 50.0, "roundness": 0.0, "feather": 50.0}),
        ),
        (
            "vignette r=0",
            Kind::Rgb16,
            "filter.vignette",
            json!({"amount": -50.0, "midpoint": 50.0, "roundness": 0.0, "feather": 50.0}),
            json!({"amount": -52.0, "midpoint": 50.0, "roundness": 0.0, "feather": 50.0}),
        ),
        (
            "vignette r=-50",
            Kind::Rgb8,
            "filter.vignette",
            json!({"amount": -50.0, "midpoint": 50.0, "roundness": -50.0, "feather": 50.0}),
            json!({"amount": -52.0, "midpoint": 50.0, "roundness": -50.0, "feather": 50.0}),
        ),
        (
            "vignette r=-50",
            Kind::Rgb16,
            "filter.vignette",
            json!({"amount": -50.0, "midpoint": 50.0, "roundness": -50.0, "feather": 50.0}),
            json!({"amount": -52.0, "midpoint": 50.0, "roundness": -50.0, "feather": 50.0}),
        ),
        (
            "vignette r=-50 ft=100",
            Kind::Rgb8,
            "filter.vignette",
            json!({"amount": -50.0, "midpoint": 50.0, "roundness": -50.0, "feather": 100.0}),
            json!({"amount": -52.0, "midpoint": 50.0, "roundness": -50.0, "feather": 100.0}),
        ),
        (
            "vignette r=-50 ft=100",
            Kind::Rgb16,
            "filter.vignette",
            json!({"amount": -50.0, "midpoint": 50.0, "roundness": -50.0, "feather": 100.0}),
            json!({"amount": -52.0, "midpoint": 50.0, "roundness": -50.0, "feather": 100.0}),
        ),
        (
            "noise mono",
            Kind::Rgb8,
            "filter.noise",
            json!({"amount": 15.0, "monochrome": true}),
            json!({"amount": 16.0, "monochrome": true}),
        ),
        (
            "noise mono",
            Kind::Rgb16,
            "filter.noise",
            json!({"amount": 15.0, "monochrome": true}),
            json!({"amount": 16.0, "monochrome": true}),
        ),
        (
            "noise color",
            Kind::Rgb8,
            "filter.noise",
            json!({"amount": 15.0, "monochrome": false}),
            json!({"amount": 16.0, "monochrome": false}),
        ),
        (
            "noise color",
            Kind::Rgb16,
            "filter.noise",
            json!({"amount": 15.0, "monochrome": false}),
            json!({"amount": 16.0, "monochrome": false}),
        ),
    ];

    eprintln!("load average: {}", load());
    eprintln!("| 深さ・レベル・効果・スレッド | p50 ms | p95 ms | 最大 ms | 回数 |");
    eprintln!("|---|---|---|---|---|");
    for level in [2u8, 1] {
        let runs = if level == 2 { RUNS } else { 10 };
        let thread_list: &[usize] = if level == 2 { &[3, 4, 16] } else { &[3] };
        for &threads in thread_list {
            let p = pool(threads);
            for (name, kind, op, p0, p1) in &cases {
                let d0 = make_doc(*kind, op, p0.clone());
                let d1 = make_doc(*kind, op, p1.clone());
                let hit = u64::from(kind.prefix().is_some()) + 1;
                let clock = clock();
                let mut samples = Vec::with_capacity(runs);
                for run in 0..WARMUP + runs {
                    let alt = run % 2 == 1;
                    let (before, after) = if alt { (&d0, &d1) } else { (&d1, &d0) };
                    let (ns, _) =
                        p.install(|| once(&engine, &inputs, before, after, level, hit, &clock));
                    if run >= WARMUP {
                        samples.push(ns);
                    }
                }
                let s = Stats::from_samples(samples).unwrap();
                row(
                    &format!("{}・レベル {level}・{name}・{threads}", kind.label()),
                    &s,
                );
            }
        }
    }
}

/// M19 段 3 の典型のチェーン（docs/editing.md §19.9）：
/// 1) 典型 6 操作チェーン（露出 → トーン → カーブ → 色相彩度明度 → 自然な彩度 → ビネット。roundness=0 と roundness=-50）
/// 2) 参考 9 操作チェーン（段 2 の 8 操作チェーン ＋ ビネット）
///
/// 先頭（露出）と末尾（ビネット）を変えたときのレベル 2・レベル 1 の時間（3・4・16 スレッド）。
#[test]
#[ignore]
fn bench_typical_chain_m19() {
    let engine = Engine::new().unwrap();
    let input = photo(1).generate().unwrap();
    let inputs = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(input.clone(), Digest::default()).unwrap(),
    )]);

    let doc_typical = |sixteen: bool, roundness: f64, tail_only: bool, alt: bool| {
        let mut ops = Vec::new();
        if sixteen {
            ops.push((
                "image.convert",
                json!({"format": "rgb16", "colors": 256, "dither": "none", "matte": [255, 255, 255]}),
            ));
        }
        ops.push((
            "adjust.exposure",
            json!({ "ev": if !tail_only && alt { 0.35 } else { 0.3 } }),
        ));
        ops.push((
            "adjust.tone",
            json!({ "contrast": 15, "shadows": 25, "highlights": -20 }),
        ));
        ops.push((
            "adjust.curves",
            json!({ "master": [[0.0, 0.0], [0.3, 0.25], [0.7, 0.78], [1.0, 1.0]] }),
        ));
        ops.push((
            "adjust.hsl",
            json!({ "hue": 5, "saturation": 10, "lightness": 3 }),
        ));
        ops.push((
            "adjust.vibrance",
            json!({ "vibrance": 30, "saturation": 5 }),
        ));
        ops.push((
            "filter.vignette",
            json!({
                "amount": if tail_only && alt { -52.0 } else { -50.0 },
                "midpoint": 50.0,
                "roundness": roundness,
                "feather": 50.0
            }),
        ));
        chain(&ops)
    };

    let doc_9ops = |sixteen: bool, tail_only: bool, alt: bool| {
        let mut ops = Vec::new();
        if sixteen {
            ops.push((
                "image.convert",
                json!({"format": "rgb16", "colors": 256, "dither": "none", "matte": [255, 255, 255]}),
            ));
        }
        ops.push((
            "adjust.exposure",
            json!({ "ev": if !tail_only && alt { 0.35 } else { 0.3 } }),
        ));
        ops.push((
            "adjust.tone",
            json!({ "contrast": 15, "shadows": 25, "highlights": -20 }),
        ));
        ops.push((
            "adjust.curves",
            json!({ "master": [[0.0, 0.0], [0.3, 0.25], [0.7, 0.78], [1.0, 1.0]] }),
        ));
        ops.push((
            "adjust.white_balance",
            json!({ "temperature": 12, "tint": -5 }),
        ));
        ops.push((
            "adjust.hsl",
            json!({ "hue": 5, "saturation": 10, "lightness": 3 }),
        ));
        ops.push((
            "adjust.vibrance",
            json!({ "vibrance": 30, "saturation": 5 }),
        ));
        ops.push((
            "adjust.color_balance",
            json!({ "shadowsCyanRed": -10, "highlightsYellowBlue": -8 }),
        ));
        ops.push((
            "adjust.channel_mixer",
            json!({ "red": { "r": 95, "g": 5, "b": 0, "constant": 0 } }),
        ));
        ops.push((
            "filter.vignette",
            json!({
                "amount": if tail_only && alt { -52.0 } else { -50.0 },
                "midpoint": 50.0,
                "roundness": 0.0,
                "feather": 50.0
            }),
        ));
        chain(&ops)
    };

    eprintln!("load average: {}", load());
    eprintln!("| 深さ・レベル・チェーン・編集操作・スレッド | p50 ms | p95 ms | 最大 ms | 回数 |");
    eprintln!("|---|---|---|---|---|");
    for sixteen in [false, true] {
        let depth = if sixteen { "16 bit" } else { "8 bit" };
        let head = u64::from(sixteen);
        for level in [2u8, 1] {
            for threads in [3, 4, 16] {
                let p = pool(threads);
                let configs: &[(&str, Graph, Graph, u64)] = &[
                    (
                        "典型6(r=0)・先頭",
                        doc_typical(sixteen, 0.0, false, false),
                        doc_typical(sixteen, 0.0, false, true),
                        head + 1,
                    ),
                    (
                        "典型6(r=0)・末尾",
                        doc_typical(sixteen, 0.0, true, false),
                        doc_typical(sixteen, 0.0, true, true),
                        head + 6,
                    ),
                    (
                        "典型6(r=-50)・先頭",
                        doc_typical(sixteen, -50.0, false, false),
                        doc_typical(sixteen, -50.0, false, true),
                        head + 1,
                    ),
                    (
                        "参考9(r=0)・先頭",
                        doc_9ops(sixteen, false, false),
                        doc_9ops(sixteen, false, true),
                        head + 1,
                    ),
                ];
                for (label, d0, d1, hit) in configs {
                    let runs = if level == 2 { RUNS } else { 10 };
                    let clock = clock();
                    let mut samples = Vec::with_capacity(runs);
                    for run in 0..WARMUP + runs {
                        let alt = run % 2 == 1;
                        let (before, after) = if alt { (d0, d1) } else { (d1, d0) };
                        let (ns, _) = p
                            .install(|| once(&engine, &inputs, before, after, level, *hit, &clock));
                        if run >= WARMUP {
                            samples.push(ns);
                        }
                    }
                    let s = Stats::from_samples(samples).unwrap();
                    row(&format!("{depth}・レベル {level}・{label}・{threads}"), &s);
                }
            }
        }
    }
}

/// M19 段 3 の保存（等倍 24MP。docs/editing.md §19.9）：24MP の写真にぼかし σ=50・σ=250、アンシャープ r=50・r=250、
/// ビネット、ノイズをレベル 0（等倍）で描く時間（3・4・16 スレッド）。
#[test]
#[ignore]
fn bench_filter_save_24mp() {
    let engine = Engine::new().unwrap();
    let rgb8 = photo(1).generate().unwrap();
    let shapes_rgb8 = BTreeMap::from([(InputId(0), rgb8.shape())]);
    let conv_rgba8 = chain(&[(
        "image.convert",
        json!({"format": "rgba8", "colors": 256, "dither": "none", "matte": [255, 255, 255]}),
    )]);
    let rgba8 = engine
        .render(
            &engine.compile(&conv_rgba8, &shapes_rgb8).unwrap(),
            &BTreeMap::from([(
                InputId(0),
                InputValue {
                    value: rgb8.clone(),
                    source: Digest::default(),
                },
            )]),
            &NoMonitor,
        )
        .unwrap()
        .outputs[0]
        .value
        .clone();
    let conv_rgb16 = chain(&[(
        "image.convert",
        json!({"format": "rgb16", "colors": 256, "dither": "none", "matte": [255, 255, 255]}),
    )]);
    let rgb16 = engine
        .render(
            &engine.compile(&conv_rgb16, &shapes_rgb8).unwrap(),
            &BTreeMap::from([(
                InputId(0),
                InputValue {
                    value: rgb8.clone(),
                    source: Digest::default(),
                },
            )]),
            &NoMonitor,
        )
        .unwrap()
        .outputs[0]
        .value
        .clone();

    let cases: Vec<(&str, &Value, Graph)> = vec![
        (
            "8bit blur σ=50",
            &rgb8,
            chain(&[("filter.gaussian_blur", json!({"radius": 50.0}))]),
        ),
        (
            "8bit blur σ=250",
            &rgb8,
            chain(&[("filter.gaussian_blur", json!({"radius": 250.0}))]),
        ),
        (
            "rgba8 blur σ=250",
            &rgba8,
            chain(&[("filter.gaussian_blur", json!({"radius": 250.0}))]),
        ),
        (
            "16bit blur σ=250",
            &rgb16,
            chain(&[("filter.gaussian_blur", json!({"radius": 250.0}))]),
        ),
        (
            "8bit unsharp r=50",
            &rgb8,
            chain(&[(
                "filter.unsharp_mask",
                json!({"amount": 120.0, "radius": 50.0, "threshold": 0}),
            )]),
        ),
        (
            "8bit unsharp r=250",
            &rgb8,
            chain(&[(
                "filter.unsharp_mask",
                json!({"amount": 120.0, "radius": 250.0, "threshold": 0}),
            )]),
        ),
        (
            "8bit vignette r=0",
            &rgb8,
            chain(&[(
                "filter.vignette",
                json!({"amount": -50.0, "midpoint": 50.0, "roundness": 0.0, "feather": 50.0}),
            )]),
        ),
        (
            "8bit vignette r=-50",
            &rgb8,
            chain(&[(
                "filter.vignette",
                json!({"amount": -50.0, "midpoint": 50.0, "roundness": -50.0, "feather": 50.0}),
            )]),
        ),
        (
            "8bit noise mono",
            &rgb8,
            chain(&[("filter.noise", json!({"amount": 15.0, "monochrome": true}))]),
        ),
        (
            "8bit noise color",
            &rgb8,
            chain(&[("filter.noise", json!({"amount": 15.0, "monochrome": false}))]),
        ),
    ];

    eprintln!("load average: {}", load());
    eprintln!("| 24MP 等倍・操作・スレッド | p50 ms | p95 ms | 最大 ms | 回数 |");
    eprintln!("|---|---|---|---|---|");
    for threads in [3, 4, 16] {
        let p = pool(threads);
        for (name, val, g) in &cases {
            let shapes = BTreeMap::from([(InputId(0), val.shape())]);
            let plan = engine.compile(g, &shapes).unwrap();
            let inputs = BTreeMap::from([(
                InputId(0),
                InputValue {
                    value: (*val).clone(),
                    source: Digest::default(),
                },
            )]);
            let clock = clock();
            let s = p
                .install(|| measure(&clock, 1, 5, |_| engine.render(&plan, &inputs, &NoMonitor)))
                .unwrap();
            row(&format!("{name}・{threads}"), &s);
        }
    }
}

/// M19 段 4 のプレビュー（NFR-11・docs/editing.md §19.5 / §19.9）：24MP の写真（8 ビット・16 ビット）に
/// `image.rotate` を適用し、角度をドラッグ（12.5° ↔ 12.7°）してレベル 2・レベル 1 で描き直す時間（3・4・16 スレッド）。
/// `lanczos3` はレベル 1 以上で `bilinear` に降りるため、実測で `bilinear` と同等になることも合わせて確認する。
#[test]
#[ignore]
fn bench_rotate_preview_24mp() {
    let engine = Engine::new().unwrap();
    let input = photo(1).generate().unwrap();
    let inputs = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(input.clone(), Digest::default()).unwrap(),
    )]);

    let make_doc = |sixteen: bool, canvas: &str, filter: &str, angle: f64| {
        let mut ops = Vec::new();
        if sixteen {
            ops.push((
                "image.convert",
                json!({"format": "rgb16", "colors": 256, "dither": "none", "matte": [255, 255, 255]}),
            ));
        }
        ops.push((
            "image.rotate",
            json!({ "angle": angle, "canvas": canvas, "filter": filter }),
        ));
        chain(&ops)
    };

    let configs = [
        ("crop/lanczos3(→bilinear)", "crop", "lanczos3"),
        ("crop/bilinear", "crop", "bilinear"),
        ("crop/nearest", "crop", "nearest"),
        ("keep/lanczos3(→bilinear)", "keep", "lanczos3"),
        ("expand/lanczos3(→bilinear)", "expand", "lanczos3"),
    ];

    eprintln!("load average: {}", load());
    eprintln!("| 深さ・レベル・回転・スレッド | p50 ms | p95 ms | 最大 ms | 回数 |");
    eprintln!("|---|---|---|---|---|");
    for sixteen in [false, true] {
        let depth = if sixteen { "16 bit" } else { "8 bit" };
        let hit = u64::from(sixteen) + 1;
        for level in [2u8, 1] {
            let runs = if level == 2 { RUNS } else { 10 };
            let thread_list: &[usize] = if level == 2 { &[3, 4, 16] } else { &[3] };
            for &threads in thread_list {
                let p = pool(threads);
                for (label, canvas, filter) in configs {
                    let d0 = make_doc(sixteen, canvas, filter, 12.5);
                    let d1 = make_doc(sixteen, canvas, filter, 12.7);
                    let clock = clock();
                    let mut samples = Vec::with_capacity(runs);
                    for run in 0..WARMUP + runs {
                        let alt = run % 2 == 1;
                        let (before, after) = if alt { (&d0, &d1) } else { (&d1, &d0) };
                        let (ns, _) =
                            p.install(|| once(&engine, &inputs, before, after, level, hit, &clock));
                        if run >= WARMUP {
                            samples.push(ns);
                        }
                    }
                    let s = Stats::from_samples(samples).unwrap();
                    row(&format!("{depth}・レベル {level}・{label}・{threads}"), &s);
                }
            }
        }
    }
}

/// M19 段 4 の保存（等倍 24MP。docs/editing.md §19.5 / §19.9）：24MP の写真（8 bit・16 bit・rgba8）に
/// `image.rotate`（12.5°、`crop`/`keep`/`expand` × `lanczos3`/`bilinear`/`nearest`）をレベル 0 で描く時間（3・4・16 スレッド）。
#[test]
#[ignore]
fn bench_rotate_save_24mp() {
    let engine = Engine::new().unwrap();
    let rgb8 = photo(1).generate().unwrap();
    let shapes_rgb8 = BTreeMap::from([(InputId(0), rgb8.shape())]);
    let conv = |fmt: &str| {
        let g = chain(&[(
            "image.convert",
            json!({"format": fmt, "colors": 256, "dither": "none", "matte": [255, 255, 255]}),
        )]);
        engine
            .render(
                &engine.compile(&g, &shapes_rgb8).unwrap(),
                &BTreeMap::from([(
                    InputId(0),
                    InputValue {
                        value: rgb8.clone(),
                        source: Digest::default(),
                    },
                )]),
                &NoMonitor,
            )
            .unwrap()
            .outputs[0]
            .value
            .clone()
    };
    let rgba8 = conv("rgba8");
    let rgb16 = conv("rgb16");

    let cases: Vec<(&str, &Value, Graph)> = vec![
        (
            "8bit crop lanczos3",
            &rgb8,
            chain(&[(
                "image.rotate",
                json!({"angle": 12.5, "canvas": "crop", "filter": "lanczos3"}),
            )]),
        ),
        (
            "8bit keep lanczos3",
            &rgb8,
            chain(&[(
                "image.rotate",
                json!({"angle": 12.5, "canvas": "keep", "filter": "lanczos3"}),
            )]),
        ),
        (
            "8bit expand lanczos3",
            &rgb8,
            chain(&[(
                "image.rotate",
                json!({"angle": 12.5, "canvas": "expand", "filter": "lanczos3"}),
            )]),
        ),
        (
            "rgba8 expand lanczos3",
            &rgba8,
            chain(&[(
                "image.rotate",
                json!({"angle": 12.5, "canvas": "expand", "filter": "lanczos3"}),
            )]),
        ),
        (
            "16bit crop lanczos3",
            &rgb16,
            chain(&[(
                "image.rotate",
                json!({"angle": 12.5, "canvas": "crop", "filter": "lanczos3"}),
            )]),
        ),
        (
            "16bit expand lanczos3",
            &rgb16,
            chain(&[(
                "image.rotate",
                json!({"angle": 12.5, "canvas": "expand", "filter": "lanczos3"}),
            )]),
        ),
        (
            "8bit crop bilinear",
            &rgb8,
            chain(&[(
                "image.rotate",
                json!({"angle": 12.5, "canvas": "crop", "filter": "bilinear"}),
            )]),
        ),
        (
            "8bit crop nearest",
            &rgb8,
            chain(&[(
                "image.rotate",
                json!({"angle": 12.5, "canvas": "crop", "filter": "nearest"}),
            )]),
        ),
    ];

    eprintln!("load average: {}", load());
    eprintln!("| 24MP 等倍・回転・スレッド | p50 ms | p95 ms | 最大 ms | 回数 |");
    eprintln!("|---|---|---|---|---|");
    for threads in [3, 4, 16] {
        let p = pool(threads);
        for (name, val, g) in &cases {
            let shapes = BTreeMap::from([(InputId(0), val.shape())]);
            let plan = engine.compile(g, &shapes).unwrap();
            let inputs = BTreeMap::from([(
                InputId(0),
                InputValue {
                    value: (*val).clone(),
                    source: Digest::default(),
                },
            )]);
            let clock = clock();
            let s = p
                .install(|| measure(&clock, 1, 5, |_| engine.render(&plan, &inputs, &NoMonitor)))
                .unwrap();
            row(&format!("{name}・{threads}"), &s);
        }
    }
}

/// M19 段 5（案 1 `Preview::ScaledFullAnalysis`・NFR-11・24MP ヒストグラム解析）：
/// 1. 24MP（Rgb8 / Rgb16）の `image.histogram` 解析時間（3・4・16 スレッド）。
/// 2. 24MP レベル 2 のチェーン `exposure -> auto_levels / auto_white_balance -> tone` で、
///    自動操作の引数変更（NFR-11 対象：ヒストグラム・SEAM_NODE ともキャッシュヒット）と
///    上流 `exposure` 変更（NFR-11 対象外：等倍上流＋ヒストグラム＋SEAM_NODE 再縮小）を測る。
/// 3. 24MP レベル 3（750×500）の表示用ヒストグラム集計時間。
#[test]
#[ignore]
fn bench_auto_adjust_preview_24mp() {
    use kura_engine::analysis::NoParams;
    use kura_engine::analysis::image::histogram::{Histogram, count_raster};

    let engine = Engine::new().unwrap();
    let rgb8 = photo(1).generate().unwrap();
    let shapes_rgb8 = BTreeMap::from([(InputId(0), rgb8.shape())]);
    let conv_g = chain(&[(
        "image.convert",
        json!({"format": "rgb16", "colors": 256, "dither": "none", "matte": [255, 255, 255]}),
    )]);
    let rgb16 = engine
        .render(
            &engine.compile(&conv_g, &shapes_rgb8).unwrap(),
            &BTreeMap::from([(
                InputId(0),
                InputValue {
                    value: rgb8.clone(),
                    source: Digest::default(),
                },
            )]),
            &NoMonitor,
        )
        .unwrap()
        .outputs[0]
        .value
        .clone();
    let inputs_8 = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(rgb8.clone(), Digest::default()).unwrap(),
    )]);
    let inputs_16 = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(rgb16.clone(), Digest::default()).unwrap(),
    )]);

    let clk = clock();
    eprintln!("load average: {}", load());
    eprintln!("| 24MP ヒストグラム解析・スレッド | p50 ms | p95 ms | 最大 ms | 回数 |");
    eprintln!("|---|---|---|---|---|");
    for threads in [3, 4, 16] {
        let p = pool(threads);
        for (label, val) in [
            ("8bit image.histogram", &rgb8),
            ("16bit image.histogram", &rgb16),
        ] {
            let s = p
                .install(|| {
                    measure(&clk, WARMUP, RUNS, |_| {
                        engine.analyze::<Histogram>(val, &NoParams {}, &NoMonitor)
                    })
                })
                .unwrap();
            row(&format!("{label}・{threads}"), &s);
        }
    }

    // レベル 3 (750×500) 表示用ヒストグラム集計
    let Value::Image(img8) = &rgb8 else { panic!() };
    let lv3 = downscale(&img8.px, 3, &NoMonitor, None).unwrap();
    eprintln!(
        "\n| 表示用ヒストグラム（レベル 3: 750×500）・スレッド | p50 ms | p95 ms | 最大 ms | 回数 |"
    );
    eprintln!("|---|---|---|---|---|");
    for threads in [3, 4, 16] {
        let p = pool(threads);
        let s = p
            .install(|| measure(&clk, WARMUP, RUNS, |_| count_raster(&lv3, &NoMonitor)))
            .unwrap();
        row(&format!("レベル 3 count_raster・{threads}"), &s);
    }

    // 24MP レベル 2：自動操作の引数変更（NFR-11）と上流変更（対象外）
    eprintln!("\n| 24MP レベル 2 自動補正（案 1）・スレッド | p50 ms | p95 ms | 最大 ms | 回数 |");
    eprintln!("|---|---|---|---|---|");
    let doc_al = |ev: f64, clip: f64| {
        chain(&[
            ("adjust.exposure", json!({"ev": ev})),
            (
                "adjust.auto_levels",
                json!({"clip": clip, "perChannel": false}),
            ),
            ("adjust.tone", json!({"contrast": 10.0})),
        ])
    };
    let doc_wb = |ev: f64, amount: f64| {
        chain(&[
            ("adjust.exposure", json!({"ev": ev})),
            ("adjust.auto_white_balance", json!({"amount": amount})),
            ("adjust.tone", json!({"contrast": 10.0})),
        ])
    };
    let opts = RenderOptions::default();
    for threads in [3, 4, 16] {
        let p = pool(threads);
        for (depth, inputs) in [("8bit", &inputs_8), ("16bit", &inputs_16)] {
            let shapes: BTreeMap<InputId, _> =
                inputs.iter().map(|(k, v)| (*k, v.value.shape())).collect();

            // (a) auto_levels 引数変更（NFR-11：SEAM_NODE＋ヒストグラムヒット）
            let mut cache = NodeCache::new(4 << 30);
            let warm = engine.compile(&doc_al(0.3, 0.05), &shapes).unwrap();
            let lp = engine.plan_level(&warm, 2).unwrap();
            assert_eq!(lp.plan.level(), 2, "{:?}", lp.fallback);
            let wr = p.install(|| {
                engine
                    .render_cached(&lp.plan, inputs, &mut cache, &opts, &NoMonitor)
                    .unwrap()
            });
            assert_eq!(wr.stats.analysis_solved, 1);
            let mut samples = Vec::with_capacity(RUNS);
            for run in 0..WARMUP + RUNS {
                let clip = 0.1 + 0.05 * (run as f64);
                let g = doc_al(0.3, clip);
                let ns = p.install(|| {
                    let start = clk();
                    let plan = engine.compile(&g, &shapes).unwrap();
                    let lp = engine.plan_level(&plan, 2).unwrap();
                    let r = engine
                        .render_cached(&lp.plan, inputs, &mut cache, &opts, &NoMonitor)
                        .unwrap();
                    let end = clk();
                    assert!(r.stats.hits >= 1, "SEAM_NODE が外れました");
                    assert_eq!(r.stats.misses, 2);
                    assert_eq!(r.stats.analysis_hits, 1);
                    assert_eq!(r.stats.analysis_solved, 0);
                    end - start
                });
                if run >= WARMUP {
                    samples.push(ns);
                }
            }
            row(
                &format!("{depth} auto_levels 引数変更・{threads}"),
                &Stats::from_samples(samples).unwrap(),
            );

            // (b) auto_white_balance 引数変更（NFR-11：SEAM_NODE＋ヒストグラムヒット）
            let mut cache = NodeCache::new(4 << 30);
            let warm = engine.compile(&doc_wb(0.3, 5.0), &shapes).unwrap();
            let lp = engine.plan_level(&warm, 2).unwrap();
            assert_eq!(lp.plan.level(), 2, "{:?}", lp.fallback);
            let wr = p.install(|| {
                engine
                    .render_cached(&lp.plan, inputs, &mut cache, &opts, &NoMonitor)
                    .unwrap()
            });
            assert_eq!(wr.stats.analysis_solved, 1);
            let mut samples = Vec::with_capacity(RUNS);
            for run in 0..WARMUP + RUNS {
                let amount = 10.0 + (run as f64);
                let g = doc_wb(0.3, amount);
                let ns = p.install(|| {
                    let start = clk();
                    let plan = engine.compile(&g, &shapes).unwrap();
                    let lp = engine.plan_level(&plan, 2).unwrap();
                    let r = engine
                        .render_cached(&lp.plan, inputs, &mut cache, &opts, &NoMonitor)
                        .unwrap();
                    let end = clk();
                    assert!(r.stats.hits >= 1, "SEAM_NODE が外れました");
                    assert_eq!(r.stats.misses, 2);
                    assert_eq!(r.stats.analysis_hits, 1);
                    assert_eq!(r.stats.analysis_solved, 0);
                    end - start
                });
                if run >= WARMUP {
                    samples.push(ns);
                }
            }
            row(
                &format!("{depth} auto_white_balance 引数変更・{threads}"),
                &Stats::from_samples(samples).unwrap(),
            );
        }

        // (c) 上流 exposure 変更（NFR-11 対象外・8bit 記録用：等倍 exposure＋ヒストグラム＋SEAM_NODE 再計算）
        let shapes_8: BTreeMap<InputId, _> = inputs_8
            .iter()
            .map(|(k, v)| (*k, v.value.shape()))
            .collect();
        let mut cache = NodeCache::new(4 << 30);
        let warm = engine.compile(&doc_al(-0.6, 1.0), &shapes_8).unwrap();
        let lp = engine.plan_level(&warm, 2).unwrap();
        p.install(|| {
            engine
                .render_cached(&lp.plan, &inputs_8, &mut cache, &opts, &NoMonitor)
                .unwrap()
        });
        let mut samples = Vec::with_capacity(10);
        for run in 0..2 + 10 {
            let ev = -0.5 + 0.05 * (run as f64);
            let g = doc_al(ev, 1.0);
            let ns = p.install(|| {
                let start = clk();
                let plan = engine.compile(&g, &shapes_8).unwrap();
                let lp = engine.plan_level(&plan, 2).unwrap();
                let r = engine
                    .render_cached(&lp.plan, &inputs_8, &mut cache, &opts, &NoMonitor)
                    .unwrap();
                let end = clk();
                assert_eq!(r.stats.analysis_solved, 1);
                assert!(r.stats.misses >= 4);
                end - start
            });
            if run >= 2 {
                samples.push(ns);
            }
        }
        row(
            &format!("8bit 上流 exposure 変更→auto_levels・{threads}"),
            &Stats::from_samples(samples).unwrap(),
        );
    }
}

/// 負荷の目安（`sysctl -n vm.loadavg`。取れなければ空）。
fn load() -> String {
    std::process::Command::new("sysctl")
        .args(["-n", "vm.loadavg"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}
