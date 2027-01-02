//! `ops/audio/compress.rs` の参照実装照合テスト（ADR-297）。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Arc;

use kura_engine::analysis::audio::compress_state::{CompressState, CompressStateParams};
use kura_engine::analysis::{Analysis, AnalyzeCx};
use kura_engine::audio::AudioKernel;
use kura_engine::audio::dynamics::frames_of_ms;
use kura_engine::audio::state::{STATE_GRID, StatefulKernel};
use kura_engine::error::IssueCode;
use kura_engine::limits::Limits;
use kura_engine::monitor::NoMonitor;
use kura_engine::op::Op;
use kura_engine::ops::audio::compress::{Compress, CompressParams, examples, machine};
use kura_engine::value::{AUDIO_CHUNK, Audio, Value};
use kura_test_support::testing::dynamics::{DynParams, reference};

fn planes(a: &Audio) -> Vec<Vec<f32>> {
    a.to_planes()
        .unwrap()
        .into_iter()
        .map(|p| p.to_vec())
        .collect()
}
fn bits(p: &[Vec<f32>]) -> Vec<Vec<u32>> {
    p.iter()
        .map(|c| c.iter().map(|x| x.to_bits()).collect())
        .collect()
}

fn kernel(p: &CompressParams, a: &Arc<Audio>) -> StatefulKernel {
    let limits = Limits::default();
    let cx = AnalyzeCx {
        mon: &NoMonitor,
        limits: &limits,
    };
    let state = CompressStateParams::of(p);
    let t = CompressState::run(&state, &Value::Audio(a.clone()), &cx).unwrap();
    let m = machine(
        &state,
        a.rate(),
        a.channels(),
        kura_engine::math::db_to_gain(p.gain_db),
        p.mix / 100.0,
    )
    .unwrap();
    StatefulKernel::new(Arc::new(m), STATE_GRID, Arc::new(t), a.clone()).unwrap()
}

/// 試験の操作 `test.dyn` の引数に変換する（素朴な参照で照合するため）。hold が参照の切り捨てと同じフレームになることを確認する。
fn to_dyn(p: &CompressParams, rate: u32, channels: usize) -> DynParams {
    assert_eq!(
        kura_engine::audio::dynamics::frames_of(p.hold_ms / 1_000.0, rate),
        frames_of_ms(p.hold_ms, rate),
        "hold のフレームが参照と違う"
    );
    DynParams::of_compress(p, rate, channels)
}
/// すべての例で、エンジンで描いた値が素朴な参照（`test.dyn` の参照に引数を変換したもの。状態の表を使わない）とビット一致し、
/// 警告が推論の扱いのとおり。表を使う例は、カーネルの系列も参照と一致し、7 フレームずつ逆順に描いても同じ。
#[test]
fn examples_match_the_reference() {
    let engine = kura_engine::Engine::new().unwrap();
    for ex in examples() {
        let input = ex.inputs[0].generate().unwrap();
        let Value::Audio(a) = &input else { panic!() };
        let x = planes(a);
        let graph = kura_test_support::testing::single_node_graph(
            Compress::ID,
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
            "mono-ignores-mid-side" => &[
                IssueCode::BandDropped,
                IssueCode::FrequencyClamped,
                IssueCode::MidSideIgnored,
            ],
            _ => &[],
        };
        assert_eq!(codes, want_codes, "{}", ex.name);
        if let Some(k) = ex.params.plain_factor() {
            let want: Vec<Vec<f32>> = x
                .iter()
                .map(|c| c.iter().map(|v| (f64::from(*v) * k) as f32).collect())
                .collect();
            assert_eq!(bits(&planes(got)), bits(&want), "{}", ex.name);
            continue;
        }
        let (want, want_series) =
            reference(&to_dyn(&ex.params, a.rate(), a.channels()), a).unwrap();
        assert_eq!(bits(&planes(got)), bits(&want), "{} 出力", ex.name);
        assert!(
            want_series.iter().flatten().any(|y| *y < -0.5),
            "{} 圧縮が掛かっていない",
            ex.name
        );
        let k = kernel(&ex.params, a);
        let n = a.frames() as u64;
        let series = kura_engine::audio::render_series_span(&k, 0, n, &NoMonitor).unwrap();
        assert_eq!(bits(&series), bits(&want_series), "{} 系列", ex.name);
        // 7 フレームずつ逆順（キャッシュの使えない経路）に音を描いても同じ。区間ごとに格子の先頭から流し直すので、先頭の 210
        // フレームと、チャンクの境・終わりの前後 21 フレームずつ
        let c = AUDIO_CHUNK as u64;
        let mut ranges = vec![(0, n.min(210))];
        ranges.extend(
            (1..=n / c)
                .map(|k| k * c)
                .chain([n])
                .map(|b| (b.saturating_sub(21), (b + 21).min(n))),
        );
        ranges.reverse();
        let w = k.lane_width();
        let mut back = vec![vec![f32::NAN; a.frames()]; a.channels()];
        for lane in 0..a.channels() / w {
            for &(from, to) in &ranges {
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
        for &(from, to) in &ranges {
            let (f, t) = (from as usize, to as usize);
            for (ch, (got, want)) in back.iter().zip(&want).enumerate() {
                assert_eq!(
                    bits(&[got[f..t].to_vec()]),
                    bits(&[want[f..t].to_vec()]),
                    "{} チャンネル {ch} の [{from}, {to}) 7 ずつ逆順",
                    ex.name
                );
            }
        }
    }
}
