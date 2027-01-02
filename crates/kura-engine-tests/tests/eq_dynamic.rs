//! E57（M18 段 4。docs/editing.md §17・§18.8、ADR-246）：ダイナミック EQ（`audio.eq` v2 の動くバンド）の値の規約。
//!
//! - 静的な曲線：中心（シェルフは棚の中）の周波数の定常の正弦で、出力の利得が「バンドの利得 ＋ 曲線の量」（ニー 6 dB の
//!   滑らかな曲線を式どおりに書いたもの）と ±0.1 dB（＋ 刻み Δ の半分）。型はベル・ローシェルフ・ハイシェルフ、幅は負と正、
//!   比は 1・4・100、レートは 44.1・48・96 kHz。水準は曲線の上・ニーの中・ニーの下端の近く、周波数は中心と中心の外。M/S の
//!   バンドは M だけ・S だけの入力で確認し、自分の信号が小さく反対の信号が大きい入力では動かない（動きを外した値とビット一致）。
//! - しきい値より下（ニーの下端より小さい水準だけ）の入力では、動きを外した引数の値とビット一致する（係数は静的な段そのもの）。
//! - 時定数：幅いっぱいに動く大きな入力の始まりから、動いた量が幅の 63% に届くまでが attack、入力が小さくなってから 37% に
//!   戻るまでが release（どちらも ±1 格子 ＋ 刻みの丸めの 1 格子）。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// 試験の側の比べ（dB・パワー）は OS の libm でよい（値はエンジンの外）
#![allow(clippy::disallowed_methods, clippy::print_stderr)]

use kura_engine::audio::biquad;
use kura_engine::digest::Digest;
use kura_engine::op::Op;
use kura_engine::ops::audio::eq::{
    Band, BandChannel, BandType, DEFAULT_Q, Eq, EqParams, Phase, band, moving,
};
use kura_engine::ops::audio::eq_dynamic::{DYN_GRID, DYN_KNEE_DB, DYN_STEP_DB};
use kura_engine::render::Engine;
use kura_engine::testgen::InputGen;
use kura_engine::value::{Audio, AudioMeta};
use kura_engine::{NoMonitor, Value};
use kura_test_support::testing::{render_full, single_node_graph};
use std::sync::Arc;

fn params(bands: Vec<Band>) -> EqParams {
    EqParams {
        bands,
        phase: Phase::Minimum,
        gain_db: 0.0,
    }
}

fn render(engine: &Engine, p: &EqParams, input: &Value) -> Vec<Vec<f32>> {
    let g = single_node_graph(Eq::ID, Eq::VERSION, serde_json::to_value(p).unwrap()).unwrap();
    let r = render_full(engine, &g, input.clone(), Digest::default(), &NoMonitor).unwrap();
    let Value::Audio(a) = &r.outputs[0].value else {
        panic!()
    };
    planes(a)
}

fn planes(a: &Audio) -> Vec<Vec<f32>> {
    (0..a.channels())
        .map(|c| {
            let mut p = vec![0f32; a.frames()];
            a.read(c, 0, &mut p).unwrap();
            p
        })
        .collect()
}

fn value(rate: u32, planes: Vec<Vec<f32>>) -> Value {
    Value::Audio(Arc::new(
        Audio::new(
            rate,
            planes.into_iter().map(Arc::new).collect(),
            AudioMeta::default(),
        )
        .unwrap(),
    ))
}

/// 振幅 `amp`・周波数 `freq` の正弦（位相 0 から）。
fn sine(rate: u32, freq: f64, amp: f64, frames: usize) -> Vec<f32> {
    let w = 2.0 * std::f64::consts::PI * freq / f64::from(rate);
    (0..frames)
        .map(|i| (amp * kura_engine::math::sin(w * i as f64)) as f32)
        .collect()
}

/// `sine` を先頭の 0.2 秒でなめらかに立ち上げたもの（0.5 − 0.5·cos。急に始めると検出のフィルタの過渡が定常の振幅を
/// 超え、遅い release がその量を保ち続ける）。
fn tone(rate: u32, freq: f64, amp: f64, frames: usize) -> Vec<f32> {
    let fade = (0.2 * f64::from(rate)) as usize;
    let mut x = sine(rate, freq, amp, frames);
    for (i, v) in x.iter_mut().enumerate().take(fade) {
        let u = i as f64 / fade as f64;
        *v =
            (f64::from(*v) * (0.5 - 0.5 * kura_engine::math::cos(std::f64::consts::PI * u))) as f32;
    }
    x
}

/// 区間 [from, to) の出力のパワー ÷ 入力のパワー（dB）。
fn gain_db(input: &[f32], output: &[f32], from: usize, to: usize) -> f64 {
    let p = |v: &[f32]| -> f64 { v[from..to].iter().map(|x| f64::from(*x).powi(2)).sum() };
    10.0 * (p(output) / p(input)).log10()
}

/// 曲線の量（dB。ニー W の滑らかな曲線を式どおりに書いたもの。`audio::dynamics::Curve` を使わない）。
fn curve(level_db: f64, threshold: f64, ratio: f64, range: f64) -> f64 {
    let slope = 1.0 - 1.0 / ratio;
    let d = level_db - threshold;
    let w = DYN_KNEE_DB;
    let r = if 2.0 * d <= -w {
        0.0
    } else if 2.0 * d < w {
        slope * (d + 0.5 * w).powi(2) / (2.0 * w)
    } else {
        slope * d
    };
    r.min(range)
}

/// 静的な曲線：定常の正弦（attack 0.1 ms・release 2.5 秒で、平滑した量がピークの曲線の量に張り付く）の出力の利得が、
/// バンドの利得 ＋ 曲線の量で設計した段の応答と ±0.1 dB（＋ Δ/2）。検出はサンプルのピークなので、周波数はサンプルの格子とずらす
/// （周期がサンプルの整数倍だと、サンプルが真のピークに乗らない。48 kHz の 8 kHz は 6 サンプルごとで最大 1.25 dB 低い）。
#[test]
fn e57_static_curve_matches_the_formula() {
    let engine = Engine::new().unwrap();
    let mut worst = 0f64;
    let mut cases = 0;
    for rate in [44_100u32, 48_000, 96_000] {
        let fs = f64::from(rate);
        // （型, バンドの周波数, 正弦の周波数）。シェルフは棚の中（検出のローパス・ハイパスの通る箇所）で測る。中心から外れた箇所
        // （検出のフィルタが削る箇所・シェルフの肩の外）も、検出の水準と段の応答の式どおり
        for (kind, f0, f) in [
            (BandType::Bell, 1_000.0, 1_003.0),
            (BandType::LowShelf, 2_000.0, 251.0),
            (BandType::HighShelf, 1_000.0, 8_111.0),
            (BandType::Bell, 1_000.0, 2_003.0),
            (BandType::LowShelf, 2_000.0, 4_003.0),
            (BandType::HighShelf, 1_000.0, 503.0),
        ] {
            for range in [-12.0, 9.0] {
                for ratio in [1.0, 4.0, 100.0] {
                    // 曲線の上・ニーの中（水準 −22 はしきい値 −24 から 2 dB 上で、幅 6 dB のニーの中）・ニーの下端の近く
                    for (amp_db, threshold) in [(-6.0, -30.0), (-22.0, -24.0), (-20.0, -24.0)] {
                        let g0 = 2.0;
                        let q = if kind == BandType::Bell { 1.4 } else { 0.8 };
                        let p = params(vec![moving(
                            band(kind, f0, g0, q),
                            threshold,
                            range,
                            0.1,
                            2_500.0,
                            ratio,
                        )]);
                        let n = (fs * 1.2) as usize;
                        let amp = 10f64.powf(amp_db / 20.0);
                        let x = tone(rate, f, amp, n);
                        let out = render(&engine, &p, &value(rate, vec![x.clone()]));
                        let got = gain_db(&x, &out[0], n / 2, n);
                        // 検出の水準：正弦の振幅 × 検出のフィルタの応答
                        let w0 = 2.0 * std::f64::consts::PI * f0 / fs;
                        let w = 2.0 * std::f64::consts::PI * f / fs;
                        let side = match kind {
                            BandType::LowShelf => biquad::lowpass(w0, DEFAULT_Q),
                            BandType::HighShelf => biquad::highpass(w0, DEFAULT_Q),
                            _ => biquad::bandpass(w0, q),
                        };
                        let level = amp_db + side.db(w);
                        let moved = curve(level, threshold, ratio, range.abs());
                        let g = (g0 + range.signum() * moved).clamp(-30.0, 30.0);
                        let section = match kind {
                            BandType::LowShelf => biquad::shelf(w0, q, g, fs, false),
                            BandType::HighShelf => biquad::shelf(w0, q, g, fs, true),
                            _ => biquad::peaking(w0, q, g),
                        };
                        let want = section.db(w);
                        let err = (got - want).abs();
                        worst = worst.max(err);
                        cases += 1;
                        assert!(
                            err <= 0.1 + DYN_STEP_DB / 2.0,
                            "{kind:?} {rate} Hz 幅 {range} 比 {ratio} {amp_db} dB：{got:.3} dB（式 {want:.3} dB・動いた量 {moved:.3}）"
                        );
                    }
                }
            }
        }
    }
    // M/S：M のバンドは M だけ（L = R）、S のバンドは S だけ（L = −R）の入力で、同じ式どおりに動く。もう片方の信号には効かない
    let rate = 48_000;
    let fs = f64::from(rate);
    let n = (fs * 1.2) as usize;
    let amp_db = -6.0;
    let amp = 10f64.powf(amp_db / 20.0);
    let x = tone(rate, 1_003.0, amp, n);
    let neg: Vec<f32> = x.iter().map(|v| -v).collect();
    for (channel, r) in [(BandChannel::Mid, &x), (BandChannel::Side, &neg)] {
        let mut b = moving(
            band(BandType::Bell, 1_000.0, 0.0, 1.0),
            -30.0,
            -12.0,
            0.1,
            2_500.0,
            4.0,
        );
        b.channel = channel;
        let out = render(
            &engine,
            &params(vec![b]),
            &value(rate, vec![x.clone(), r.clone()]),
        );
        // M = (L + R)/2・S = (L − R)/2 はどちらも振幅 amp の正弦
        let moved = curve(amp_db, -30.0, 4.0, 12.0);
        for (c, input) in [(0, &x), (1, r)] {
            let got = gain_db(input, &out[c], n / 2, n);
            assert!(
                (got + moved).abs() <= 0.1 + DYN_STEP_DB / 2.0,
                "{channel:?}：チャンネル {c} {got:.3} dB（式 {:.3}）",
                -moved
            );
        }
        // 反対の信号だけの入力（M のバンドに S だけ・S のバンドに M だけ）では動かない（0 dB の段のまま。入力と同じ値）
        let other: Vec<f32> = if channel == BandChannel::Mid {
            neg.clone()
        } else {
            x.clone()
        };
        let mut b = moving(
            band(BandType::Bell, 1_000.0, 0.0, 1.0),
            -30.0,
            -12.0,
            0.1,
            2_500.0,
            4.0,
        );
        b.channel = channel;
        let out = render(
            &engine,
            &params(vec![b]),
            &value(rate, vec![x.clone(), other.clone()]),
        );
        assert_eq!(out[0], x, "{channel:?}：反対の信号には効かない");
        assert_eq!(out[1], other, "{channel:?}：反対の信号には効かない");
        // 検出は自分の信号だけ：自分の信号が小さく（−40 dB。ニーの下端より下）、反対の信号が大きい（−6 dB。L・R も大きい）
        // 入力では、動きを外した引数の値とビット一致する（L/R や反対の信号で検出していれば動く）
        let small = tone(rate, 1_003.0, 10f64.powf(-40.0 / 20.0), n);
        let large = tone(rate, 1_003.0, amp, n);
        let (m, s) = if channel == BandChannel::Mid {
            (&small, &large)
        } else {
            (&large, &small)
        };
        let l: Vec<f32> = m.iter().zip(s).map(|(a, b)| a + b).collect();
        let r: Vec<f32> = m.iter().zip(s).map(|(a, b)| a - b).collect();
        let mut b = moving(
            band(BandType::Bell, 1_000.0, 2.0, 1.0),
            -30.0,
            -12.0,
            0.1,
            2_500.0,
            4.0,
        );
        b.channel = channel;
        let still = Band {
            dynamic: None,
            ..b.clone()
        };
        let input = value(rate, vec![l, r]);
        let a = render(&engine, &params(vec![b]), &input);
        let c = render(&engine, &params(vec![still]), &input);
        for (p, q) in a.iter().zip(&c) {
            assert!(
                p.iter().zip(q).all(|(u, v)| u.to_bits() == v.to_bits()),
                "{channel:?}：反対の信号で動いた"
            );
        }
    }
    eprintln!("E57 静的な曲線：{cases} 組・最大の差 {worst:.4} dB");
}

/// しきい値より下：ニーの下端より小さい水準の入力では、動きを外した引数の値とビット一致する。
#[test]
fn e57_below_threshold_equals_the_static_band() {
    let engine = Engine::new().unwrap();
    // 振幅 −60〜−30 dBFS の音（検出のフィルタの応答は 0 dB 以下なので、ニーの下端 −23 dB に届かない）
    let input = InputGen::Swell {
        rate: 48_000,
        channels: 2,
        frames: 40_000,
        freqs: vec![1_000, 300, 7_000],
        from_db: -60,
        to_db: -30,
    }
    .generate()
    .unwrap();
    let dynamic = |b: Band| moving(b, -20.0, -12.0, 0.1, 50.0, 100.0);
    let moved = params(vec![
        dynamic(band(BandType::LowShelf, 200.0, 3.0, 0.707)),
        dynamic(band(BandType::Bell, 1_000.0, -2.0, 2.0)),
        {
            let mut b = dynamic(band(BandType::Bell, 300.0, 1.0, 1.0));
            b.channel = BandChannel::Mid;
            b
        },
        dynamic(band(BandType::HighShelf, 6_000.0, 0.0, 0.707)),
        band(BandType::Bell, 4_000.0, 4.0, 1.0),
    ]);
    let still = EqParams {
        bands: moved
            .bands
            .iter()
            .map(|b| Band {
                dynamic: None,
                ..b.clone()
            })
            .collect(),
        ..moved.clone()
    };
    let a = render(&engine, &moved, &input);
    let b = render(&engine, &still, &input);
    for (x, y) in a.iter().zip(&b) {
        assert!(x.iter().zip(y).all(|(p, q)| p.to_bits() == q.to_bits()));
    }
}

/// 時定数：幅いっぱいに動く入力（0 dBFS の正弦。しきい値 −60・比 100 で、ほぼすべてのサンプルで曲線の量が幅に張り付く）が
/// 始まってから、格子ごとの利得（格子の中の出力のパワー ÷ 入力のパワー）が幅の 63% に届くまでが attack、−80 dBFS に
/// 下がってから 37% に戻るまでが release（どちらも、格子の先頭で決めた段で格子を描くので ±1 格子、刻みの丸めで ＋1 格子）。
#[test]
fn e57_attack_and_release_follow_the_parameters() {
    let engine = Engine::new().unwrap();
    for (rate, attack_ms, release_ms, range) in [
        (48_000u32, 20.0, 100.0, -12.0),
        (48_000, 2.0, 500.0, -12.0),
        (96_000, 10.0, 200.0, 9.0),
    ] {
        let fs = f64::from(rate);
        // サンプルが零点の近くに乗らない周波数（零点のサンプルでは曲線の量が 0 になり、attack が遅れて見える）
        let f = 5_111.0;
        let loud = (0.4 * fs) as usize;
        let n = loud + (3.0 * release_ms / 1_000.0 * fs) as usize;
        let mut x = sine(rate, f, 1.0, n);
        for v in &mut x[loud..] {
            *v *= 1e-4;
        }
        let p = params(vec![moving(
            band(BandType::Bell, f, 0.0, 1.0),
            -60.0,
            range,
            attack_ms,
            release_ms,
            100.0,
        )]);
        let out = render(&engine, &p, &value(rate, vec![x.clone()]));
        let grid = DYN_GRID as usize;
        let cell = |c: usize| gain_db(&x, &out[0], c * grid, (c + 1) * grid);
        let moved = |c: usize| cell(c) * range.signum();
        let full = range.abs();
        let ctx = format!("{rate} Hz・attack {attack_ms} ms・release {release_ms} ms・幅 {range}");
        // attack：動いた量が幅の 63% 以上になる最初の格子
        let a63 = (0..loud / grid)
            .find(|&c| moved(c) >= full * (1.0 - (-1f64).exp()))
            .unwrap_or_else(|| panic!("{ctx}：attack が 63% に届かない"));
        let want = attack_ms / 1_000.0 * fs / grid as f64;
        assert!(
            (a63 as f64 - want) >= -1.0 && (a63 as f64 - want) <= 2.0,
            "{ctx}：attack の 63% が格子 {a63}（引数 {want:.1}）"
        );
        // 大きな入力の終わりでは幅いっぱい
        assert!(
            (moved(loud / grid - 1) - full).abs() <= DYN_STEP_DB,
            "{ctx}：幅に届かない"
        );
        // release：小さくなってから動いた量が幅の 37% 以下になる最初の格子（入力が小さくなった格子の次から数える。
        // 段の過渡が 2 格子ほど残るので、その先から探す）
        let start = loud / grid + 1;
        let r37 = (start + 2..n / grid)
            .find(|&c| moved(c) <= full * (-1f64).exp())
            .unwrap_or_else(|| panic!("{ctx}：release が 37% に戻らない"));
        let want = loud as f64 / grid as f64 + release_ms / 1_000.0 * fs / grid as f64;
        assert!(
            (r37 as f64 - want) >= -1.0 && (r37 as f64 - want) <= 2.0,
            "{ctx}：release の 37% が格子 {r37}（引数 {want:.1}）"
        );
    }
}
