//! M17 段 1：状態を運ぶ操作の実行器の経路（docs/editing.md §18.1・§18.2）。試験の操作 `test.iir1`（登録しない。
//! `testing::stateful`）で、状態の表を申告した解析としてストリーミングで解き、表から区間を描くカーネルが、どの経路（全体の描画・範囲の描画・
//! 表示の経路・ストリーム・保存）でも先頭から順に流した参照とビット一致することと、ストリーミング求解の数・見積もりを確認する。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;

use kura_engine::doc::{Graph, InputId, OutputId};
use kura_engine::render::area::AreaRequest;
use kura_engine::render::cache::{FingerprintedInput, NodeCache};
use kura_engine::render::estimate::{EstimateSpec, Source};
use kura_engine::render::region::Area;
use kura_engine::render::view::ViewRequest;
use kura_engine::render::{Engine, InputValue, Plan};
use kura_engine::testgen::InputGen;
use kura_engine::value::{AUDIO_CHUNK, Audio, AudioMeta};
use kura_engine::{Digest, NoMonitor, Value};
use kura_test_support::testing::region::check_region;
use kura_test_support::testing::stateful::{
    Iir1Params, OP_ID, engine as stateful_engine, reference, solves,
};
use serde_json::json;

const C: u64 = AUDIO_CHUNK as u64;

fn engine() -> Engine {
    stateful_engine().unwrap()
}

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

fn audio(v: &Value) -> Arc<Audio> {
    match v {
        Value::Audio(a) => a.clone(),
        _ => panic!("音声ではありません"),
    }
}

/// 引数（b1 は乱数の文書の引数（0.01 刻み）と重ならない値にして、表を解いた回数が他のテストと混ざらないようにする）。
fn params(b0: f64, a1: f64, lookahead: u64, link: bool, grid: u64) -> Iir1Params {
    Iir1Params {
        b0,
        b1: 0.1234,
        a1,
        lookahead,
        link,
        grid,
        wet: 0.8,
        gain_db: -1.0,
    }
}

/// 試験の操作のチェーン（`before` の操作を前に置く）。
fn chain(before: &[(&str, serde_json::Value)], iirs: &[Iir1Params]) -> Graph {
    let mut g = Graph::new_single();
    let mut seed = 1;
    for (op, p) in before {
        g.push_linear(op, 1, p.clone(), seed).unwrap();
        seed += 1;
    }
    for p in iirs {
        g.push_linear(OP_ID, 1, serde_json::to_value(p).unwrap(), seed)
            .unwrap();
        seed += 1;
    }
    g
}

fn compile(engine: &Engine, g: &Graph, input: &Value) -> Plan {
    engine
        .compile(g, &BTreeMap::from([(InputId(0), input.shape())]))
        .unwrap()
}

fn render(engine: &Engine, plan: &Plan, input: &Value) -> Value {
    let plain = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: input.clone(),
            source: Digest([3; 32]),
        },
    )]);
    engine
        .render(plan, &plain, &NoMonitor)
        .unwrap()
        .outputs
        .swap_remove(0)
        .value
}

fn fin(input: &Value) -> BTreeMap<InputId, FingerprintedInput> {
    BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(input.clone(), Digest([3; 32])).unwrap(),
    )])
}

/// 参照をチェーンに順に適用する。
fn reference_chain(input: &Value, iirs: &[Iir1Params]) -> Value {
    let mut a = audio(input);
    for p in iirs {
        let planes = reference(p, &a).unwrap();
        a = Arc::new(
            Audio::new(
                a.rate(),
                planes.into_iter().map(Arc::new).collect(),
                a.meta.clone(),
            )
            .unwrap(),
        );
    }
    Value::Audio(a)
}

fn same_bits(a: &Value, b: &Value) -> bool {
    let (a, b) = (audio(a), audio(b));
    a.channels() == b.channels()
        && a.frames() == b.frames()
        && (0..a.channels()).all(|ch| {
            let mut x = vec![0f32; a.frames()];
            let mut y = vec![0f32; b.frames()];
            a.read(ch, 0, &mut x).unwrap();
            b.read(ch, 0, &mut y).unwrap();
            x.iter().zip(&y).all(|(p, q)| p.to_bits() == q.to_bits())
        })
}

/// 入れ子のチェーン（状態を運ぶ操作 3 つ。格子 C・3·4,096・2C、先読み・リンク）：全体の描画（一括の経路）・範囲の描画（キャッシュの上限
/// 0 と 1 GiB）・ストリーム・保存（WAV・FLAC・Ogg Vorbis。Ogg は 2 回のストリーミング）のどれも、先頭から順に流した参照とビット一致する。
/// 表は描画ごとに 1 回ずつ解く（入れ子のストリーミング求解の窓ごとに解き直さない。キャッシュがあれば 2 回目から解かない。保存は
/// Ogg Vorbis の 2 回のストリーミングでも 1 回）。
#[test]
fn nested_chain_matches_the_reference() {
    let engine = engine();
    let input = noise(2, 3 * C + 17, 5);
    let iirs = [
        params(0.4, -0.7, 0, false, C),
        params(0.9, 0.3, 37, true, 3 * 4_096),
        params(-0.5, -0.2, 5, false, 2 * C),
    ];
    let g = chain(&[], &iirs);
    let plan = compile(&engine, &g, &input);
    let want = reference_chain(&input, &iirs);
    // 一括の経路
    let got = render(&engine, &plan, &input);
    assert!(same_bits(&got, &want), "render が参照と違う");
    let counts = || iirs.iter().map(|p| solves(&p.state())).collect::<Vec<_>>();
    // 範囲の描画
    for cap in [0u64, 1 << 30] {
        let mut cache = NodeCache::new(cap);
        for (round, area) in [
            Area::span(C + 5, C + 6),
            Area::span(2 * C - 3, 2 * C + 100),
            Area::span(3 * C, 3 * C + 17),
        ]
        .into_iter()
        .enumerate()
        {
            let before = counts();
            let r = engine
                .render_area(
                    &plan,
                    &fin(&input),
                    &mut cache,
                    &AreaRequest {
                        output: OutputId(0),
                        area: area.clone(),
                    },
                    None,
                    &NoMonitor,
                )
                .unwrap();
            let what = format!("上限 {cap}・{round} 回目");
            check_region(&r.value, &want, &area).unwrap_or_else(|m| panic!("{what}: {m}"));
            assert_eq!((r.stats.fallbacks, r.stats.rebased), (0, 0), "{what}");
            let once = u64::from(!(cap > 0 && round > 0));
            let solved: Vec<u64> = counts().iter().zip(&before).map(|(a, b)| a - b).collect();
            assert_eq!(solved, [once; 3], "{what}: {:?}", r.stats);
        }
    }
    // ストリームのダイジェスト
    let d = engine
        .digest_audio_output(
            &plan,
            &fin(&input),
            &mut NodeCache::new(0),
            OutputId(0),
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(d, want.digest().unwrap());
    // 保存（ストリーミングで書く）
    let codecs = kura_engine::codec::CodecSet::pinned();
    for (format, opts) in [
        ("wav", json!({ "float": true })),
        ("flac", json!({ "bits": 24 })),
        ("ogg", json!({})),
    ] {
        let (bytes, _) = codecs
            .encode_bytes(&want, format, &opts, &NoMonitor)
            .unwrap();
        let before = counts();
        let mut cache = NodeCache::new(0);
        let mut stream = engine
            .output_stream(&plan, &fin(&input), &mut cache, OutputId(0), &NoMonitor)
            .unwrap();
        let mut out = std::io::Cursor::new(Vec::new());
        codecs
            .encode_stream(&mut stream, format, &opts, &mut out, &NoMonitor)
            .unwrap();
        assert_eq!(out.into_inner(), bytes, "{format}");
        let solved: Vec<u64> = counts().iter().zip(&before).map(|(a, b)| a - b).collect();
        assert_eq!(solved, [1; 3], "{format}");
    }
}

/// 16 段のチェーン：チェーンの深さだけストリーミング求解が入れ子になる（再帰）が、デバッグのビルドのスタックで描け、見積もりも入れ子ごとに
/// 1 度ずつ数えて終わる（指数的に増えない）。値は参照と同じ。
#[test]
fn deep_chains_render_and_estimate() {
    let engine = engine();
    let input = noise(1, 2 * C + 5, 6);
    let iirs: Vec<Iir1Params> = (0..16)
        .map(|i| {
            params(
                0.3 + i as f64 / 40.0,
                -0.5,
                (i % 3) as u64,
                false,
                [C, 3 * 4_096, 2 * C][i % 3],
            )
        })
        .collect();
    let g = chain(&[("audio.gain", json!({ "db": -2.0 }))], &iirs);
    let plan = compile(&engine, &g, &input);
    let want = reference_chain(
        &render(
            &engine,
            &compile(
                &engine,
                &chain(&[("audio.gain", json!({ "db": -2.0 }))], &[]),
                &input,
            ),
            &input,
        ),
        &iirs,
    );
    let area = Area::span(C + 10, C + 20);
    let spec = EstimateSpec::new(4)
        .all_inputs(&plan, Source::Held)
        .area(OutputId(0), area.clone());
    let est = engine.estimate(&plan, &spec, None).unwrap();
    assert!(est.peak > 0);
    let before: Vec<u64> = iirs.iter().map(|p| solves(&p.state())).collect();
    let r = engine
        .render_area(
            &plan,
            &fin(&input),
            &mut NodeCache::new(0),
            &AreaRequest {
                output: OutputId(0),
                area: area.clone(),
            },
            None,
            &NoMonitor,
        )
        .unwrap();
    check_region(&r.value, &want, &area).unwrap();
    let solved: Vec<u64> = iirs
        .iter()
        .zip(&before)
        .map(|(p, b)| solves(&p.state()) - b)
        .collect();
    assert_eq!(solved, [1; 16]);
}

/// 表示の経路の 1 操作：表に入れない引数（wet・gainDb）だけの編集操作は表を解き直さない。状態に効く引数の編集操作は 1 回解き直す。
#[test]
fn output_only_changes_reuse_the_table() {
    let engine = engine();
    let input = noise(2, 3 * C, 7);
    let trim = [("audio.trim", json!({ "start": 1_234, "end": 3 * C - 9 }))];
    let p0 = params(0.4, -0.6, 3, true, C);
    let req = ViewRequest {
        output: OutputId(0),
        area: Area::span(C, C + 4_000),
        focus: None,
    };
    let mut cache = NodeCache::new(1 << 30);
    let plan = compile(&engine, &chain(&trim, std::slice::from_ref(&p0)), &input);
    let before = solves(&p0.state());
    let first = engine
        .render_view(&plan, &fin(&input), &mut cache, &req, None, &NoMonitor)
        .unwrap();
    assert_eq!(solves(&p0.state()) - before, 1);
    let mut prev = first.view;
    for (p, expected) in [
        (
            Iir1Params {
                gain_db: 3.0,
                wet: 0.5,
                ..p0.clone()
            },
            0,
        ),
        (
            Iir1Params {
                b0: 0.7,
                ..p0.clone()
            },
            1,
        ),
    ] {
        let expected: u64 = expected;
        let g = chain(&trim, std::slice::from_ref(&p));
        let plan = compile(&engine, &g, &input);
        let want = render(&engine, &plan, &input);
        let before = solves(&p.state());
        let got = engine
            .render_view(
                &plan,
                &fin(&input),
                &mut cache,
                &req,
                Some(&prev),
                &NoMonitor,
            )
            .unwrap();
        check_region(got.view.value(), &want, &req.area).unwrap();
        assert_eq!(solves(&p.state()) - before, expected, "{:?}", got.area);
        prev = got.view;
    }
}

/// 上流の編集操作が表示の外だけを変える（末尾のフェードアウト）：状態を運ぶ操作の表の入力は変わるが、表示の区間は前の値と共有
/// できるので、表を流し直さない（描くチャンクのないノードは解析を解かない）。値は `render` と同じ。状態を運ぶ操作が出力の
/// ノードのときと、後ろに gain が続くとき。
#[test]
fn changes_outside_the_view_do_not_solve() {
    let engine = engine();
    let input = noise(2, 4 * C, 8);
    let p = params(0.4, -0.6, 0, false, C);
    let fade = |out: u64| {
        (
            "audio.fade",
            json!({ "fadeIn": 0, "fadeOut": out, "curve": "linear" }),
        )
    };
    for tail in [false, true] {
        let doc = |out| {
            let mut g = chain(&[fade(out)], std::slice::from_ref(&p));
            if tail {
                g.push_linear("audio.gain", 1, json!({ "db": -3.0 }), 99)
                    .unwrap();
            }
            g
        };
        let req = ViewRequest {
            output: OutputId(0),
            area: Area::span(100, C / 2),
            focus: None,
        };
        let mut cache = NodeCache::new(1 << 30);
        let plan = compile(&engine, &doc(1_000), &input);
        let first = engine
            .render_view(&plan, &fin(&input), &mut cache, &req, None, &NoMonitor)
            .unwrap();
        let plan = compile(&engine, &doc(5_000), &input);
        let want = render(&engine, &plan, &input);
        let before = solves(&p.state());
        let got = engine
            .render_view(
                &plan,
                &fin(&input),
                &mut cache,
                &req,
                Some(&first.view),
                &NoMonitor,
            )
            .unwrap();
        check_region(got.view.value(), &want, &req.area).unwrap();
        assert_eq!(
            solves(&p.state()) - before,
            0,
            "後ろに gain {tail}: {:?}",
            got.area
        );
    }
}

/// 有限でないサンプル：0 としてフィルタに通し、その位置は元の値のまま（参照と同じ）。警告は全体の描画で 1 回。
#[test]
fn non_finite_samples_follow_the_rule() {
    use kura_engine::testgen::NonFiniteSample;
    let engine = engine();
    let input = InputGen::NonFinite {
        base: Box::new(InputGen::AudioNoise {
            rate: 8_000,
            channels: 2,
            frames: C + 300,
            seed: 9,
        }),
        at: vec![
            (0, 3, NonFiniteSample::Nan),
            (1, C - 1, NonFiniteSample::Inf),
            (1, C + 1, NonFiniteSample::NegInf),
        ],
    }
    .generate()
    .unwrap();
    let p = params(0.4, -0.6, 2, true, 1_000);
    let plan = compile(&engine, &chain(&[], std::slice::from_ref(&p)), &input);
    let plain = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: input.clone(),
            source: Digest([3; 32]),
        },
    )]);
    let r = engine.render(&plan, &plain, &NoMonitor).unwrap();
    let want = reference_chain(&input, &[p]);
    assert!(same_bits(&r.outputs[0].value, &want));
    let codes: Vec<_> = r.warnings.iter().map(|w| w.code).collect();
    assert_eq!(codes, [kura_engine::IssueCode::NonFiniteSamples]);
}

/// 見積もりは、範囲の描画の中で解いた表を描画の終わりまで数える：表を解くノードより後ろの段（gain）を描く間の量に、表の
/// 大きさが入る（表は範囲の描画の中の表 `Presolved` が終わりまで持つ）。
#[test]
fn estimates_hold_the_tables() {
    use kura_engine::analysis::Analysis;
    use kura_test_support::testing::stateful::Iir1State;
    let engine = engine();
    // 大きい表（格子 1。先読みの列は状態に持たないので、表を大きくするのは格子の細かさ。M18 段 1）を、範囲の描画のストリーミング求解で
    // 解き、後ろに gain を置く
    let input = noise(1, 40 * C, 10);
    let big = params(0.4, -0.6, 4_000, false, 1);
    let mut g = chain(
        &[("audio.gain", json!({ "db": -2.0 }))],
        std::slice::from_ref(&big),
    );
    g.push_linear("audio.gain", 1, json!({ "db": -1.0 }), 99)
        .unwrap();
    let plan = compile(&engine, &g, &input);
    let table = Iir1State::estimate(&big.state(), &input.shape()).bytes;
    assert!(table > 30 << 20, "{table}");
    let spec = EstimateSpec::new(1)
        .all_inputs(&plan, Source::Held)
        .area(OutputId(0), Area::span(10, 20));
    let est = engine.estimate(&plan, &spec, None).unwrap();
    let last = est.nodes.last().unwrap();
    assert!(last.at >= table, "後ろの段 {} < 表 {table}", last.at);
}

/// 見積もりは、入れ子のストリーミング求解で同じ表を何度も数えない：状態を運ぶ操作を k 段つないだチェーン（表 1 つ約 2.6 MB。格子 16）の範囲の
/// 描画の見積もりは、段の数にほぼ比例して増える（上流の表を下流の入れ子ごとに数え直すと、深さで倍々になる。レビューで
/// 見つけた。M17 段 1）。
#[test]
fn nested_estimates_grow_linearly() {
    use kura_engine::analysis::Analysis;
    use kura_test_support::testing::stateful::Iir1State;
    let engine = engine();
    let input = noise(1, 40 * C, 11);
    let p = |i: usize| params(0.3 + i as f64 / 50.0, -0.6, 8_000, false, 16);
    let table = Iir1State::estimate(&p(0).state(), &input.shape()).bytes;
    assert!(table > 2 << 20, "{table}");
    let peaks: Vec<u64> = (1..=12)
        .map(|k| {
            let iirs: Vec<Iir1Params> = (0..k).map(p).collect();
            let g = chain(&[("audio.gain", json!({ "db": -2.0 }))], &iirs);
            let plan = compile(&engine, &g, &input);
            let spec = EstimateSpec::new(4)
                .all_inputs(&plan, Source::Held)
                .area(OutputId(0), Area::span(20 * C, 21 * C));
            engine.estimate(&plan, &spec, None).unwrap().peak
        })
        .collect();
    // 1 段ふやすごとの増え方は、表 1 つと窓（16 チャンク）の値のサイズくらいで、深さによらない（増え自体が段ごとに表のサイズずつ
    // 大きくなると 2 乗。レビューで見つけた）
    let step = 2 * table + 2 * 16 * C * 4 * 4;
    let rises: Vec<u64> = peaks
        .windows(2)
        .map(|w| w[1].saturating_sub(w[0]))
        .collect();
    for r in &rises {
        assert!(*r <= step, "{peaks:?}（1 段で {step} まで）");
    }
    let (first, last) = (rises[1], rises[rises.len() - 1]);
    assert!(
        last <= first + table / 2,
        "増えが深さで伸びる：{rises:?}（表 {table}）"
    );
}

/// 計測（M17 段 1。`--release -- --ignored --nocapture`、長さは `KURA_STATEFUL_SECS`（既定 300 秒））：48 kHz ステレオの合成の
/// ソースで、trim → test.iir1 × k → gain のチェーンの、表示 16 秒の最初の描画と、出力の全体のダイジェスト（保存と同じストリーミング）の時間・
/// ソースを読んだ回数。試験の操作は 1 次の IIR なので、表のストリーミングの重さは実物の EQ（段の数に比例）より小さい。実行器の入れ子の
/// 経路の重さを見る。
#[test]
#[ignore = "計測（--release -- --ignored --nocapture）"]
fn stateful_chain_timings() {
    #![allow(clippy::disallowed_methods)]
    use kura_engine::audio::source::AudioSource;
    use kura_engine::render::cache::Fingerprint;
    use kura_test_support::testing::source::SyntheticSource;
    const RATE: u64 = 48_000;
    let secs: u64 = std::env::var("KURA_STATEFUL_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(300);
    let frames = secs * RATE;
    let engine = engine();
    for k in 1..=4usize {
        let src = Arc::new(SyntheticSource::new(RATE as u32, 2, frames, 7, 64 << 20));
        let value = Value::Audio(Arc::new(
            Audio::from_source(src.clone(), AudioMeta::default()).unwrap(),
        ));
        let shape = value.shape();
        let inputs = BTreeMap::from([(
            InputId(0),
            FingerprintedInput {
                value,
                source: Digest([1; 32]),
                fingerprint: Fingerprint(Digest([2; 32])),
            },
        )]);
        let iirs: Vec<Iir1Params> = (0..k)
            .map(|i| params(0.4 + i as f64 / 10.0, -0.7, 0, false, C))
            .collect();
        let g = chain(
            &[(
                "audio.trim",
                json!({ "start": RATE + 123, "end": frames - RATE }),
            )],
            &iirs,
        );
        let plan = engine
            .compile(&g, &BTreeMap::from([(InputId(0), shape)]))
            .unwrap();
        let at = frames / 3;
        let req = ViewRequest {
            output: OutputId(0),
            area: Area::span(at, at + 16 * RATE),
            focus: None,
        };
        let total = frames.div_ceil(C);
        let mut cache = NodeCache::new(512 << 20);
        cache.register_external(&inputs[&InputId(0)].value);
        let t = std::time::Instant::now();
        engine
            .render_view(&plan, &inputs, &mut cache, &req, None, &NoMonitor)
            .unwrap();
        let view = t.elapsed().as_secs_f64();
        let reads_view = src.stats().reads;
        let mut cache = NodeCache::new(512 << 20);
        cache.register_external(&inputs[&InputId(0)].value);
        let before = src.stats().reads;
        let t = std::time::Instant::now();
        engine
            .digest_audio_output(&plan, &inputs, &mut cache, OutputId(0), &NoMonitor)
            .unwrap();
        let save = t.elapsed().as_secs_f64();
        let reads_save = src.stats().reads - before;
        eprintln!(
            "{secs} 秒・test.iir1 × {k}：表示 {view:.2} 秒（ソース {:.1} 倍）／全体の流し {save:.2} 秒（ソース {:.1} 倍）",
            reads_view as f64 / total as f64,
            reads_save as f64 / total as f64,
        );
    }
}

/// 計測（M17 段 2 の F6。`--release -- --ignored --nocapture`）：48 kHz ステレオの短い音声（5・10・20・40 秒）に `audio.eq`
/// （2 次の段 1・8・24・48 と、8 段を M/S に適用したもの（組の幅 2））をかけ、バンドの利得を 1 操作変えたときの表示（全体。短い
/// 音声のエディタの経路）の時間。編集操作ごとに状態の表を流し直す（入力の全体を 1 回）ので、計算コスト（段 × フレーム）に比例する。
/// 中央値（5 回）。
#[test]
#[ignore = "計測（--release -- --ignored --nocapture）"]
fn eq_step_timings() {
    #![allow(clippy::disallowed_methods)]
    use kura_engine::ops::audio::eq::{Band, BandChannel, BandType, EqParams, Phase, band};
    let engine = engine();
    const FREQS: [f64; 16] = [
        60.0, 90.0, 120.0, 180.0, 250.0, 350.0, 500.0, 700.0, 1_000.0, 1_400.0, 2_000.0, 2_800.0,
        4_000.0, 5_600.0, 8_000.0, 11_000.0,
    ];
    let bells = |n: usize, gain: f64| -> Vec<Band> {
        FREQS
            .iter()
            .step_by(16 / n.max(1))
            .take(n)
            .enumerate()
            .map(|(i, f)| band(BandType::Bell, *f, gain - i as f64 * 0.5, 1.2))
            .collect()
    };
    let cuts = |n: usize| -> Vec<Band> {
        (0..n)
            .map(|i| {
                let low = i % 2 == 0;
                let mut c = band(
                    if low {
                        BandType::LowCut
                    } else {
                        BandType::HighCut
                    },
                    if low {
                        30.0 + i as f64
                    } else {
                        16_000.0 - i as f64
                    },
                    0.0,
                    0.7,
                );
                c.slope = 96;
                c
            })
            .collect()
    };
    // （名前, 段を作る）
    type Make = Box<dyn Fn(f64) -> Vec<Band>>;
    let cases: Vec<(&str, Make)> = vec![
        ("段 1", Box::new(move |g| bells(1, g))),
        ("段 8", Box::new(move |g| bells(8, g))),
        ("段 24", Box::new(move |g| [bells(8, g), cuts(2)].concat())),
        ("段 48", Box::new(move |g| [bells(16, g), cuts(4)].concat())),
        (
            "段 8・M/S",
            Box::new(move |g| {
                bells(8, g)
                    .into_iter()
                    .enumerate()
                    .map(|(i, mut b)| {
                        b.channel = if i % 2 == 0 {
                            BandChannel::Mid
                        } else {
                            BandChannel::Side
                        };
                        b
                    })
                    .collect()
            }),
        ),
    ];
    for secs in [5u64, 10, 20, 40] {
        let input = InputGen::AudioNoise {
            rate: 48_000,
            channels: 2,
            frames: secs * 48_000,
            seed: 7,
        }
        .generate()
        .unwrap();
        for (name, make) in &cases {
            let doc = |gain: f64| {
                let p = EqParams {
                    bands: make(gain),
                    phase: Phase::Minimum,
                    gain_db: 0.0,
                };
                let mut g = Graph::new_single();
                g.push_linear("audio.eq", 1, serde_json::to_value(&p).unwrap(), 1)
                    .unwrap();
                g
            };
            let req = ViewRequest {
                output: OutputId(0),
                area: Area::All,
                focus: None,
            };
            let mut cache = NodeCache::new(512 << 20);
            let plan = compile(&engine, &doc(3.0), &input);
            let mut prev = engine
                .render_view(&plan, &fin(&input), &mut cache, &req, None, &NoMonitor)
                .unwrap()
                .view;
            let mut times = Vec::new();
            for k in 0..5 {
                let plan = compile(&engine, &doc(3.5 + k as f64 * 0.5), &input);
                let t = std::time::Instant::now();
                let got = engine
                    .render_view(
                        &plan,
                        &fin(&input),
                        &mut cache,
                        &req,
                        Some(&prev),
                        &NoMonitor,
                    )
                    .unwrap();
                times.push(t.elapsed().as_secs_f64() * 1000.0);
                prev = got.view;
            }
            times.sort_by(f64::total_cmp);
            eprintln!(
                "{secs} 秒・{name}：1 操作 {:.1} ms（中央値。最小 {:.1}・最大 {:.1}）",
                times[2], times[0], times[4]
            );
        }
    }
}

/// M17 段 7：カーネルの重さの見込み（`Engine::kernel_render_ns`）。直線位相の EQ はチャンネル × 8 ns（M/S の組も）× 描く
/// フレーム（範囲はチャンクに揃える）に、設計のキャッシュになければ設計の時間（100 ns × 2^k × (1 + FIR の本数)）を足し、最小位相・
/// 利得・外したノードは 0（空の範囲は設計の時間だけ）。キャッシュにヒットするノード（全体で描いた EQ）は数えないので、下流の利得だけを変えた計画は
/// 重くない。設計のキャッシュはプロセスで分け合う（並んで回るテストが替える）ので、設計の時間は「足した・足さない」のどちらかで見る。
#[test]
fn kernel_render_estimates_follow_the_declaration() {
    use kura_engine::ops::audio::eq::{Band, BandChannel, BandType, EqParams, Phase, band};
    let engine = kura_engine::Engine::new().unwrap();
    let frames = 4 * 48_000u64;
    let input = InputGen::AudioNoise {
        rate: 48_000,
        channels: 2,
        frames,
        seed: 3,
    }
    .generate()
    .unwrap();
    // 400 Hz・Q 2（帯域 200 Hz）は k = 12：設計は FIR 1 本で 100 × 4,096 × 2、M/S の 4 本で 100 × 4,096 × 5
    let eq = |phase: Phase, channel: BandChannel| EqParams {
        bands: vec![Band {
            channel,
            ..band(BandType::Bell, 400.0, 4.0, 2.0)
        }],
        phase,
        gain_db: 0.0,
    };
    let doc = |p: &EqParams, gain: f64, enabled: bool| {
        let mut g = Graph::new_single();
        g.push_linear("audio.eq", 1, serde_json::to_value(p).unwrap(), 1)
            .unwrap();
        g.push_linear("audio.gain", 1, json!({ "db": gain }), 2)
            .unwrap();
        if !enabled {
            g.nodes[0].enabled = false;
        }
        g
    };
    let ns = |g: &Graph, cache: &NodeCache, area: Area| {
        let plan = compile(&engine, g, &input);
        engine
            .kernel_render_ns(&plan, &fin(&input), cache, OutputId(0), area)
            .unwrap()
    };
    let either = |got: f64, frames_ns: f64, setup: f64| {
        assert!(
            got == frames_ns || got == frames_ns + setup,
            "{got} は {frames_ns} か {}",
            frames_ns + setup
        );
    };
    let empty = NodeCache::new(512 << 20);
    let lin = eq(Phase::Linear, BandChannel::All);
    either(
        ns(&doc(&lin, 0.0, true), &empty, Area::All),
        16.0 * frames as f64,
        819_200.0,
    );
    let ms = eq(Phase::Linear, BandChannel::Mid);
    either(
        ns(&doc(&ms, 0.0, true), &empty, Area::All),
        16.0 * frames as f64,
        2_048_000.0,
    );
    assert_eq!(
        ns(
            &doc(&eq(Phase::Minimum, BandChannel::All), 0.0, true),
            &empty,
            Area::All
        ),
        0.0
    );
    assert_eq!(ns(&doc(&lin, 0.0, false), &empty, Area::All), 0.0);
    // 空の範囲：描くフレームはないが、カーネルは作る（設計のキャッシュになければ設計の時間）
    either(
        ns(&doc(&lin, 0.0, true), &empty, Area::Empty),
        0.0,
        819_200.0,
    );
    // 範囲はチャンクに揃える（[10, 20) は 1 チャンク）
    let mut spans = kura_engine::render::region::Spans::new();
    spans.push(10, 20);
    either(
        ns(&doc(&lin, 0.0, true), &empty, Area::Samples(spans)),
        16.0 * C as f64,
        819_200.0,
    );
    // 全体で描いて EQ がキャッシュに入れば、下流の利得だけを変えた計画は重くない
    let mut cache = NodeCache::new(512 << 20);
    let plan = compile(&engine, &doc(&lin, 0.0, true), &input);
    let req = ViewRequest {
        output: OutputId(0),
        area: Area::All,
        focus: None,
    };
    engine
        .render_view(&plan, &fin(&input), &mut cache, &req, None, &NoMonitor)
        .unwrap();
    assert_eq!(ns(&doc(&lin, -3.0, true), &cache, Area::All), 0.0);
    // EQ の編集操作は重い
    let mut moved = lin.clone();
    moved.bands[0].gain_db = 5.0;
    either(
        ns(&doc(&moved, 0.0, true), &cache, Area::All),
        16.0 * frames as f64,
        819_200.0,
    );
}

/// 計測（M17 段 7。`RAYON_NUM_THREADS=3 cargo test --release -p kura-engine-tests --test stateful eq_linear_step_timings -- --ignored
/// --nocapture`）：48 kHz ステレオ 20 秒に直線位相の `audio.eq`（長さのラダーの段 k = 8〜16。「すべて」と M（組の幅 2））をかけ、
/// バンドの利得を 1 操作変えたときの表示（全体）の時間と、フレームあたりの ns。中央値（5 回）。重いカーネルのゲート
/// （`Op::kernel_ns_per_frame`）の式の元。
#[test]
#[ignore = "計測（--release -- --ignored --nocapture）"]
fn eq_linear_step_timings() {
    #![allow(clippy::disallowed_methods)]
    use kura_engine::ops::audio::eq::{Band, BandChannel, BandType, EqParams, Phase, band};
    let engine = engine();
    let frames = 20 * 48_000u64;
    let input = InputGen::AudioNoise {
        rate: 48_000,
        channels: 2,
        frames,
        seed: 7,
    }
    .generate()
    .unwrap();
    // 帯域から k が 8・10・12・14・16 になるベル（L ≥ 16 × 48,000 ÷ 帯域）
    for (k, freq, q) in [
        (8u32, 3_000.0, 1.0),
        (10, 1_000.0, 1.3),
        (12, 400.0, 2.0),
        (14, 100.0, 2.0),
        (16, 30.0, 2.0),
    ] {
        for channel in [BandChannel::All, BandChannel::Mid] {
            let doc = |gain: f64| {
                let p = EqParams {
                    bands: vec![Band {
                        channel,
                        ..band(BandType::Bell, freq, gain, q)
                    }],
                    phase: Phase::Linear,
                    gain_db: 0.0,
                };
                let mut g = Graph::new_single();
                g.push_linear("audio.eq", 1, serde_json::to_value(&p).unwrap(), 1)
                    .unwrap();
                g
            };
            let req = ViewRequest {
                output: OutputId(0),
                area: Area::All,
                focus: None,
            };
            let mut cache = NodeCache::new(512 << 20);
            let plan = compile(&engine, &doc(3.0), &input);
            let mut prev = engine
                .render_view(&plan, &fin(&input), &mut cache, &req, None, &NoMonitor)
                .unwrap()
                .view;
            let mut times = Vec::new();
            for i in 0..5 {
                let plan = compile(&engine, &doc(3.5 + i as f64 * 0.5), &input);
                let t = std::time::Instant::now();
                let got = engine
                    .render_view(
                        &plan,
                        &fin(&input),
                        &mut cache,
                        &req,
                        Some(&prev),
                        &NoMonitor,
                    )
                    .unwrap();
                times.push(t.elapsed().as_secs_f64() * 1000.0);
                prev = got.view;
            }
            times.sort_by(f64::total_cmp);
            eprintln!(
                "k {k}・{channel:?}：1 操作 {:.1} ms（中央値。最小 {:.1}・最大 {:.1}）・{:.1} ns / フレーム",
                times[2],
                times[0],
                times[4],
                times[2] * 1e6 / frames as f64
            );
        }
    }
}

/// 計測（M17 段 7）：直線位相の設計（`LinearEq::new`。カーネルを作るたびに 1 回）の時間。48 kHz、k = 12・14・16、「すべて」（FIR 1 本）と
/// M（組の幅 2。FIR 4 本）。中央値（5 回）。
#[test]
#[ignore = "計測（--release -- --ignored --nocapture）"]
fn eq_linear_design_timings() {
    #![allow(clippy::disallowed_methods)]
    use kura_engine::ops::audio::eq::{
        Band, BandChannel, BandType, EqParams, Phase, band, resolve,
    };
    use kura_engine::ops::audio::eq_linear::LinearEq;
    for (k, freq, q) in [(12u32, 400.0, 2.0), (14, 100.0, 2.0), (16, 30.0, 2.0)] {
        for channel in [BandChannel::All, BandChannel::Mid] {
            let p = EqParams {
                bands: vec![Band {
                    channel,
                    ..band(BandType::Bell, freq, 3.0, q)
                }],
                phase: Phase::Linear,
                gain_db: 0.0,
            };
            let r = resolve(&p, 48_000, 2).unwrap();
            let mut times = Vec::new();
            for _ in 0..5 {
                let t = std::time::Instant::now();
                let eq = LinearEq::new(&r, 2, 1.0, 48_000).unwrap();
                times.push(t.elapsed().as_secs_f64() * 1000.0);
                assert_eq!(eq.ladder.order, k);
            }
            times.sort_by(f64::total_cmp);
            eprintln!(
                "設計 k {k}・{channel:?}：{:.2} ms（中央値。最小 {:.2}・最大 {:.2}）",
                times[2], times[0], times[4]
            );
        }
    }
}

/// 計測（M17 段 2 の F5。`--release -- --ignored --nocapture`、長さは `KURA_SUBNORMAL_SECS`（既定 600 秒））：`audio.eq` の状態
/// 機械（`EqMachine`。表のストリーミングとカーネルの内容）を 48 kHz モノラルで、「信号 2 秒のあと無音」「ずっと信号（雑音）」「ずっと無音」に
/// 通し、サンプルあたりの時間と、格子（`STATE_GRID`）の境で状態にサブノーマル（と 2⁻¹⁰⁰⁰ 未満の 0 でない値）があった格子の数を
/// 出す。EQ は 2 つ：遅い極を先頭に置いたもの（20 Hz・Q 18 のベル。減衰が遅く、サブノーマルまで約 400 秒）と、速く減るもの
/// （30 Hz の 48 dB/oct のローカット・100 Hz のベル・10 kHz のハイカット。約 20 秒）。x86_64 ではサブノーマルの演算が遅い
/// ので、その差を CI の手動で起動する計測（`measure`）で見る。
#[test]
#[ignore = "計測（--release -- --ignored --nocapture）"]
fn eq_subnormal_timings() {
    #![allow(clippy::disallowed_methods)]
    use kura_engine::audio::state::{Feed, Outs, STATE_GRID, Stateful};
    use kura_engine::ops::audio::eq::{Band, BandType, EqMachine, EqParams, Phase, band, resolve};
    const RATE: u32 = 48_000;
    let secs: usize = std::env::var("KURA_SUBNORMAL_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(600);
    let n = secs * RATE as usize;
    if let Ok(info) = std::fs::read_to_string("/proc/cpuinfo")
        && let Some(line) = info.lines().find(|l| l.starts_with("model name"))
    {
        eprintln!("{line}");
    }
    let cut = |kind, freq, slope| -> Band {
        let mut b = band(kind, freq, 0.0, std::f64::consts::FRAC_1_SQRT_2);
        b.slope = slope;
        b
    };
    let configs: [(&str, Vec<Band>); 2] = [
        (
            "遅い極が先頭",
            vec![
                band(BandType::Bell, 20.0, 12.0, 18.0),
                band(BandType::Bell, 100.0, 6.0, 4.0),
                band(BandType::LowShelf, 30.0, 6.0, 4.0),
                band(BandType::Bell, 1_000.0, -3.0, 2.0),
                cut(BandType::LowCut, 30.0, 48),
                cut(BandType::HighCut, 10_000.0, 24),
            ],
        ),
        (
            "速く減る",
            vec![
                cut(BandType::LowCut, 30.0, 48),
                band(BandType::Bell, 100.0, 6.0, 4.0),
                band(BandType::Bell, 1_000.0, -3.0, 2.0),
                cut(BandType::HighCut, 10_000.0, 24),
            ],
        ),
    ];
    // 雑音（xorshift。-0.5〜0.5）
    let mut s = 0x9E37_79B9_7F4A_7C15u64;
    let noise: Vec<f32> = (0..n)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 40) as f32 / (1u64 << 24) as f32 - 0.5
        })
        .collect();
    let signal_frames = 2 * RATE as usize;
    let inputs: [(&str, Vec<f32>); 3] = [
        (
            "信号 2 秒のあと無音",
            noise
                .iter()
                .enumerate()
                .map(|(i, x)| if i < signal_frames { *x } else { 0.0 })
                .collect(),
        ),
        ("ずっと信号", noise.clone()),
        ("ずっと無音", vec![0.0; n]),
    ];
    let tiny = f64::from_bits(((1023 - 1000) as u64) << 52); // 2⁻¹⁰⁰⁰
    let grid = STATE_GRID as usize;
    let grids = n.div_ceil(grid);
    let mut out = vec![0.0f32; grid];
    for (cname, bands) in &configs {
        let p = EqParams {
            bands: bands.clone(),
            phase: Phase::Minimum,
            gain_db: 0.0,
        };
        let r = resolve(&p, RATE, 1).unwrap();
        let m = EqMachine::new(&r, 1, 1.0);
        for (iname, input) in &inputs {
            let mut st = vec![0.0; m.state_len()];
            m.init(0, &mut st);
            let (mut sub, mut small) = (0usize, 0usize);
            let (mut sub_ns, mut other_ns, mut first) = (0.0f64, 0.0f64, None);
            let t_all = std::time::Instant::now();
            for (k, a) in (0..n).step_by(grid).enumerate() {
                let b = (a + grid).min(n);
                let had = st.iter().any(|x| *x != 0.0 && x.abs() < f64::MIN_POSITIVE);
                small += usize::from(st.iter().any(|x| *x != 0.0 && x.abs() < tiny));
                let t = std::time::Instant::now();
                let mut o: [&mut [f32]; 1] = [&mut out[..b - a]];
                let planes: [&[f32]; 1] = [&input[a..b]];
                let feed = Feed::new(&planes, 0).unwrap();
                let mut outs = Outs {
                    audio: Some(&mut o),
                    series: None,
                };
                m.run(0, &mut st, a as u64, &feed, &mut outs);
                let ns = t.elapsed().as_secs_f64() * 1e9;
                if had {
                    sub += 1;
                    sub_ns += ns;
                    first.get_or_insert(k);
                } else {
                    other_ns += ns;
                }
            }
            let all = t_all.elapsed().as_secs_f64();
            let per = |ns: f64, g: usize| if g == 0 { 0.0 } else { ns / (g * grid) as f64 };
            eprintln!(
                "{cname}・{iname}：全体 {all:.2} 秒（{:.1} ns / サンプル、段 {}）。先頭にサブノーマルのある格子 {sub} / {grids}\
                 （最初 {first:?}）・2⁻¹⁰⁰⁰ 未満のある格子 {small}：サブノーマルの格子 {:.1} ns / サンプル、ほか {:.1} ns / サンプル",
                all * 1e9 / n as f64,
                m.state_len() / 4,
                per(sub_ns, sub),
                per(other_ns, grids - sub),
            );
        }
    }
}

/// 計測（M17 段 3。`--release -- --ignored --nocapture`。`RAYON_NUM_THREADS=3` で NFR-11 の判定の条件）：48 kHz ステレオの
/// 短い音声（5・10・20・40 秒）で、`audio.gain` → `audio.normalize` の手前の gain を 1 操作変えたときの表示（全体）の時間。
/// 正規化の申告（`audio.loudness_gating`）を編集操作ごとに流し直すので、`Analysis::solve_ns_per_frame` の係数を決める。中央値（5 回）。
#[test]
#[ignore = "計測（--release -- --ignored --nocapture）"]
fn normalize_step_timings() {
    #![allow(clippy::disallowed_methods)]
    let engine = engine();
    for secs in [5u64, 10, 20, 40] {
        let input = InputGen::AudioNoise {
            rate: 48_000,
            channels: 2,
            frames: secs * 48_000,
            seed: 7,
        }
        .generate()
        .unwrap();
        let doc = |db: f64| {
            let mut g = Graph::new_single();
            g.push_linear("audio.gain", 1, json!({ "db": db }), 1)
                .unwrap();
            g.push_linear(
                "audio.normalize",
                1,
                json!({ "target": -20.0, "peakLimit": null }),
                2,
            )
            .unwrap();
            g
        };
        let req = ViewRequest {
            output: OutputId(0),
            area: Area::All,
            focus: None,
        };
        let mut cache = NodeCache::new(512 << 20);
        let plan = compile(&engine, &doc(-3.0), &input);
        let mut prev = engine
            .render_view(&plan, &fin(&input), &mut cache, &req, None, &NoMonitor)
            .unwrap()
            .view;
        let mut times = Vec::new();
        for k in 0..5 {
            let plan = compile(&engine, &doc(-2.5 + k as f64 * 0.5), &input);
            let t = std::time::Instant::now();
            let got = engine
                .render_view(
                    &plan,
                    &fin(&input),
                    &mut cache,
                    &req,
                    Some(&prev),
                    &NoMonitor,
                )
                .unwrap();
            times.push(t.elapsed().as_secs_f64() * 1000.0);
            prev = got.view;
        }
        times.sort_by(f64::total_cmp);
        let frames = (secs * 48_000) as f64;
        eprintln!(
            "{secs} 秒・正規化の手前：1 操作 {:.1} ms（中央値。最小 {:.1}・最大 {:.1}）・{:.1} ns / フレーム",
            times[2],
            times[0],
            times[4],
            times[2] * 1e6 / frames
        );
    }
}
