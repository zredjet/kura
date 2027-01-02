//! `ops/audio/limit.rs` の参照実装照合テスト（ADR-297）。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use kura_engine::analysis::audio::limit_state::{LimitState, LimitStateParams};
use kura_engine::analysis::{Analysis, AnalyzeCx};
use kura_engine::audio::AudioKernel;
use kura_engine::audio::limiter::{FIX_BLOCK, FIX_OVERLAP, FIX_PASSES, Fix, LimitKernel};
use kura_engine::audio::state::STATE_GRID;
use kura_engine::error::IssueCode;
use kura_engine::limits::Limits;
use kura_engine::monitor::NoMonitor;
use kura_engine::op::Op;
use kura_engine::ops::audio::limit::{Limit, LimitParams, examples, machine};
use kura_engine::testgen::InputGen;
use kura_engine::value::{AUDIO_CHUNK, Audio, Value};
use kura_test_support::testing::limiter::reference;
use std::sync::Arc;

fn planes(a: &Audio) -> Vec<Vec<f32>> {
    (0..a.channels())
        .map(|c| {
            let mut p = vec![0f32; a.frames()];
            a.read(c, 0, &mut p).unwrap();
            p
        })
        .collect()
}
fn bits(p: &[Vec<f32>]) -> Vec<Vec<u32>> {
    p.iter()
        .map(|c| c.iter().map(|x| x.to_bits()).collect())
        .collect()
}
fn kernel(p: &LimitParams, a: &Arc<Audio>, fix: Fix) -> LimitKernel {
    let limits = Limits::default();
    let cx = AnalyzeCx {
        mon: &NoMonitor,
        limits: &limits,
    };
    let state = LimitStateParams::of(p);
    let t = LimitState::run(&state, &Value::Audio(a.clone()), &cx).unwrap();
    let m = machine(
        &state,
        a.rate(),
        a.channels(),
        kura_engine::math::db_to_gain(p.input_gain_db),
    )
    .unwrap();
    LimitKernel::new(
        Arc::new(m),
        STATE_GRID,
        Arc::new(t),
        a.clone(),
        p.ceiling_db,
        fix,
    )
    .unwrap()
}
/// 区間を 7 フレームずつ逆順に描く（先頭の 210 フレームと、ブロック・チャンクの境・終わりの前後 21 フレームずつ）。
fn draw_back(k: &LimitKernel, a: &Audio, block: u64) -> (Vec<Vec<f32>>, Vec<(u64, u64)>) {
    let n = a.frames() as u64;
    let c = AUDIO_CHUNK as u64;
    let mut ranges = vec![(0, n.min(210))];
    let mut edges: Vec<u64> = (1..=n / c).map(|k| k * c).collect();
    edges.extend((1..=(n / block).min(6)).map(|j| j * block));
    edges.push(n);
    ranges.extend(
        edges
            .into_iter()
            .map(|b| (b.saturating_sub(21), (b + 21).min(n))),
    );
    ranges.reverse();
    (draw_ranges(k, a, &ranges), ranges)
}
/// 区間ごとに 7 フレームずつ逆順に描く（描かない部分は NaN）。
fn draw_ranges(k: &LimitKernel, a: &Audio, ranges: &[(u64, u64)]) -> Vec<Vec<f32>> {
    let w = k.lane_width();
    let mut back = vec![vec![f32::NAN; a.frames()]; a.channels()];
    for lane in 0..a.channels() / w {
        for &(from, to) in ranges {
            let mut starts: Vec<u64> = (from..to).step_by(7).collect();
            starts.reverse();
            for st in starts {
                let e = (st + 7).min(to) as usize;
                let mut refs: Vec<&mut [f32]> = back[lane * w..(lane + 1) * w]
                    .iter_mut()
                    .map(|b| &mut b[st as usize..e])
                    .collect();
                k.render_lane(lane, st, &mut refs).unwrap();
            }
        }
    }
    back
}
fn assert_ranges(got: &[Vec<f32>], want: &[Vec<f32>], ranges: &[(u64, u64)], what: &str) {
    for &(from, to) in ranges {
        let (f, t) = (from as usize, to as usize);
        for (ch, (g, w)) in got.iter().zip(want).enumerate() {
            assert_eq!(
                bits(&[g[f..t].to_vec()]),
                bits(&[w[f..t].to_vec()]),
                "{what} チャンネル {ch} の [{from}, {to}) 7 ずつ逆順"
            );
        }
    }
}
/// すべての例で、エンジンで描いた値が素朴な参照（全体を順に流して修正する）とビット一致し、警告が推論の扱いのとおり。
/// カーネルの系列も参照と一致し、7 フレームずつ逆順に描いても同じ。トゥルーピークは上限以下（まとめて下げたブロックがない
/// とき）。
#[test]
fn examples_match_the_reference() {
    let engine = kura_engine::Engine::new().unwrap();
    for ex in examples() {
        let input = ex.inputs[0].generate().unwrap();
        let Value::Audio(a) = &input else { panic!() };
        let graph = kura_test_support::testing::single_node_graph(
            Limit::ID,
            1,
            serde_json::to_value(&ex.params).unwrap(),
        )
        .unwrap();
        let r = kura_test_support::testing::render_full(
            &engine,
            &graph,
            input.clone(),
            kura_engine::digest::Digest::default(),
            &NoMonitor,
        )
        .unwrap();
        let Value::Audio(got) = &r.outputs[0].value else {
            panic!()
        };
        let codes: Vec<IssueCode> = r.warnings.iter().map(|w| w.code).collect();
        let want_codes: &[IssueCode] = match ex.name {
            "non-finite-samples" => &[IssueCode::NonFiniteSamples],
            _ => &[],
        };
        assert_eq!(codes, want_codes, "{}", ex.name);
        let want = reference(&ex.params, a, FIX_BLOCK, FIX_PASSES).unwrap();
        assert_eq!(bits(&planes(got)), bits(&want.audio), "{} 出力", ex.name);
        if ex.name != "below-the-ceiling" {
            assert!(
                want.series.iter().flatten().any(|y| *y < -0.5),
                "{} 圧縮が掛かっていない",
                ex.name
            );
        }
        assert_eq!(want.lowered, 0, "{} まとめて下げた", ex.name);
        if ex.name != "non-finite-samples" {
            let m = kura_engine::analysis::loudness::analyze(got, &NoMonitor).unwrap();
            assert!(
                m.loudness.true_peak_db <= ex.params.ceiling_db,
                "{} トゥルーピーク {} > {}",
                ex.name,
                m.loudness.true_peak_db,
                ex.params.ceiling_db
            );
        }
        let k = kernel(&ex.params, a, Fix::FROZEN);
        let n = a.frames() as u64;
        let series = kura_engine::audio::render_series_span(&k, 0, n, &NoMonitor).unwrap();
        assert_eq!(bits(&series), bits(&want.series), "{} 系列", ex.name);
        let (back, ranges) = draw_back(&k, a, FIX_BLOCK);
        assert_ranges(&back, &want.audio, &ranges, ex.name);
    }
}
/// 凍結した値と違うブロック（C を割り切らない・短い）と回数の上限（1・2）でも、カーネルは参照とビット一致し、区間の切り方に
/// よらない。回数 0 ではまとめて下げる経路を通る（参照も同じブロックを下げる）。
#[test]
fn other_blocks_and_passes_match_the_reference() {
    let hard = LimitParams {
        ceiling_db: 0.0,
        input_gain_db: 18.0,
        lookahead_ms: 0.0,
        release_ms: 1.0,
        link: 0.0,
    };
    let input = (InputGen::AudioNoise {
        rate: 44_100,
        channels: 2,
        frames: 6_000,
        seed: 331,
    })
    .generate()
    .unwrap();
    let Value::Audio(a) = &input else { panic!() };
    let mut lowered = 0;
    for (block, passes) in [(777u64, 8usize), (37, 2), (300, 0), (5_000, 1), (1_024, 0)] {
        let fix = Fix { block, passes };
        let want = reference(&hard, a, block, passes).unwrap();
        lowered += want.lowered;
        let k = kernel(&hard, a, fix);
        let n = a.frames() as u64;
        let all = kura_engine::audio::render_all(&k, a.meta.clone(), &NoMonitor).unwrap();
        let Value::Audio(all) = all else { panic!() };
        assert_eq!(
            bits(&planes(&all)),
            bits(&want.audio),
            "{block} {passes} 全体"
        );
        let (back, ranges) = draw_back(&k, a, block);
        assert_ranges(&back, &want.audio, &ranges, &format!("{block} {passes}"));
        assert!(n > block || block == 5_000);
    }
    assert!(lowered > 0, "まとめて下げる経路を通っていない");
}
/// 先読み 20 ms・48 kHz（L_b 960。過去 1,940 が格子の先頭より前に届く）で、状態の格子の境 65,536 をまたぐ箇所を描いても参照と
/// ビット一致する（境のすぐ前・すぐ後・境より前の lead と K ＋ V の端、境をまたぐ 1 度の描画）。
#[test]
fn long_lookahead_crosses_the_state_grid() {
    let p = LimitParams {
        ceiling_db: -1.0,
        input_gain_db: 12.0,
        lookahead_ms: 20.0,
        release_ms: 50.0,
        link: 100.0,
    };
    let input = (InputGen::AudioNoise {
        rate: 48_000,
        channels: 2,
        frames: 70_000,
        seed: 333,
    })
    .generate()
    .unwrap();
    let Value::Audio(a) = &input else { panic!() };
    let want = reference(&p, a, FIX_BLOCK, FIX_PASSES).unwrap();
    assert_eq!(want.lowered, 0);
    let k = kernel(&p, a, Fix::FROZEN);
    let g = STATE_GRID;
    let lead = 960 + 10;
    let reach = FIX_BLOCK + FIX_OVERLAP;
    let ranges: Vec<(u64, u64)> = [g - reach - lead, g - reach, g - lead, g, g + reach]
        .into_iter()
        .rev()
        .map(|b| (b - 21, b + 21))
        .collect();
    let back = draw_ranges(&k, a, &ranges);
    assert_ranges(&back, &want.audio, &ranges, "格子の境");
    // 境をまたぐ 1 度の描画
    let (from, to) = (g - 3_000, g + 3_000);
    let mut once = vec![vec![0f32; (to - from) as usize]; 2];
    {
        let mut refs: Vec<&mut [f32]> = once.iter_mut().map(|o| o.as_mut_slice()).collect();
        k.render_lane(0, from, &mut refs).unwrap();
    }
    for (ch, (o, w)) in once.iter().zip(&want.audio).enumerate() {
        assert_eq!(
            bits(std::slice::from_ref(o)),
            bits(&[w[from as usize..to as usize].to_vec()]),
            "チャンネル {ch} の境をまたぐ描画"
        );
    }
}
/// 主の段の規約：出力 n の圧縮量 y(n) は、n を含むどの補間の窓の要る圧縮量（量子化の前。しきい値は上限 − 入力の利得 −
/// 余裕 `MAIN_MARGIN_DB`）以上（ボックスの平均・整数の和・
/// 割り算の丸めの向き）。リンクしても各チャンネルの圧縮量は独立より小さくならない。
#[test]
fn the_envelope_covers_every_window() {
    let input = (InputGen::AudioNoise {
        rate: 48_000,
        channels: 2,
        frames: 12_000,
        seed: 332,
    })
    .generate()
    .unwrap();
    let Value::Audio(a) = &input else { panic!() };
    let x = planes(a);
    let coef = kura_engine::analysis::loudness::true_peak_coefficients();
    let n = a.frames();
    for lookahead_ms in [0.0, 0.3, 5.0] {
        let p = LimitParams {
            ceiling_db: -2.0,
            input_gain_db: 9.0,
            lookahead_ms,
            release_ms: 20.0,
            link: 0.0,
        };
        let free = reference(&p, a, FIX_BLOCK, FIX_PASSES).unwrap();
        let linked = reference(
            &LimitParams {
                link: 100.0,
                ..p.clone()
            },
            a,
            FIX_BLOCK,
            FIX_PASSES,
        )
        .unwrap();
        let t = p.ceiling_db - p.input_gain_db - kura_engine::audio::limiter::MAIN_MARGIN_DB;
        for (c, xc) in x.iter().enumerate() {
            for m in 0..n + 11 {
                let mut win = [0f64; 12];
                for (j, w) in win.iter_mut().enumerate() {
                    let i = m as i64 - 11 + j as i64;
                    *w = if i < 0 || i >= n as i64 {
                        0.0
                    } else {
                        f64::from(xc[i as usize])
                    };
                }
                let e = kura_engine::math::max(
                    kura_engine::analysis::loudness::interpolated_peak(&win, &coef),
                    win[11].abs(),
                );
                let need = kura_engine::audio::dynamics::level_db(e) - t;
                if need <= 0.0 {
                    continue;
                }
                for i in m.saturating_sub(11)..=m.min(n - 1) {
                    let y = -f64::from(free.series[c][i]);
                    assert!(
                        y >= need - 1e-6,
                        "{lookahead_ms} {c} 窓 {m} サンプル {i}: {y} < {need}"
                    );
                }
            }
            for i in 0..n {
                assert!(
                    linked.series[c][i] <= free.series[c][i],
                    "{lookahead_ms} {c} {i}: リンクで圧縮量が減った"
                );
            }
        }
    }
}
