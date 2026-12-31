//! E56（M18 段 3。docs/editing.md §17・§18.8、ADR-245）：リミッター `audio.limit` v1 の出力のトゥルーピーク（ラウドネスの計測
//! `analysis::loudness::measure`）が上限を超えない（コーパスで 0 件）。下げすぎない（定常の正弦は上限の −0.1 dB 以内）。
//!
//! コーパス：ChaCha8 の雑音・ナイキスト付近の正弦・矩形・インパルス・全振幅の ±1 の交互・無音からの立ち上がり・EBU Tech 3341
//! の 15〜19 を +6・+12 dB・fixtures の音声。引数は上限 −30・−1・0 dB、入力の利得 0・12・24 dB、先読み 0・0.1・5・20 ms、
//! release 1・100・1,000 ms、リンク 0・50・100 % のすべての組（324）。合成の信号はレート 44.1・48・96 kHz とチャンネル 1〜3 を
//! 組の番号で回す（9 通りを同じ数ずつ）。
//!
//! 計測（`#[ignore]`）：`cargo test --release -p kura-engine --test suite limiter:: -- --ignored --nocapture`。修正した回数の分布・
//! まとめて下げたブロックの数・主の段の超え（修正する前）と修正した量の最大・時間。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(clippy::disallowed_methods, clippy::print_stderr)]

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;

use kura_engine::analysis::audio::limit_state::{LimitState, LimitStateParams};
use kura_engine::analysis::loudness;
use kura_engine::analysis::{Analysis, AnalyzeCx};
use kura_engine::audio::limiter::{FIX_PASSES, Fix, FixStats, LimitKernel};
use kura_engine::audio::render_all;
use kura_engine::audio::state::STATE_GRID;
use kura_engine::codec::CodecSet;
use kura_engine::doc::DecodeOptions;
use kura_engine::ops::audio::limit::{LimitParams, machine};
use kura_engine::testgen::InputGen;
use kura_engine::value::{Audio, AudioMeta};
use kura_engine::{Limits, NoMonitor, Value};

const RATES: [u32; 3] = [44_100, 48_000, 96_000];
const CEILINGS: [f64; 3] = [-30.0, -1.0, 0.0];
const GAINS: [f64; 3] = [0.0, 12.0, 24.0];
const LOOKAHEADS: [f64; 4] = [0.0, 0.1, 5.0, 20.0];
const RELEASES: [f64; 3] = [1.0, 100.0, 1_000.0];
const LINKS: [f64; 3] = [0.0, 50.0, 100.0];
/// 合成の信号の長さ（フレーム）。
const FRAMES: usize = 6_000;

/// 引数のすべての組（324）。
fn grid() -> Vec<LimitParams> {
    let mut out = Vec::new();
    for ceiling_db in CEILINGS {
        for input_gain_db in GAINS {
            for lookahead_ms in LOOKAHEADS {
                for release_ms in RELEASES {
                    for link in LINKS {
                        out.push(LimitParams {
                            ceiling_db,
                            input_gain_db,
                            lookahead_ms,
                            release_ms,
                            link,
                        });
                    }
                }
            }
        }
    }
    out
}

fn audio(rate: u32, planes: Vec<Vec<f32>>) -> Arc<Audio> {
    Arc::new(
        Audio::new(
            rate,
            planes.into_iter().map(Arc::new).collect(),
            AudioMeta::default(),
        )
        .unwrap(),
    )
}

fn sin(x: f64) -> f64 {
    kura_engine::math::sin(x)
}

const TAU: f64 = 2.0 * std::f64::consts::PI;

/// 合成の信号（`k` は組の番号。チャンネルごとに少しずつ変える）。
type Synth = fn(u32, usize, u64) -> Vec<Vec<f32>>;

fn noise(rate: u32, channels: usize, k: u64) -> Vec<Vec<f32>> {
    let v = (InputGen::AudioNoise {
        rate,
        channels: channels as u16,
        frames: FRAMES as u64,
        seed: 5_600 + k,
    })
    .generate()
    .unwrap();
    let Value::Audio(a) = v else { panic!() };
    (0..channels)
        .map(|c| {
            let mut p = vec![0f32; FRAMES];
            a.read(c, 0, &mut p).unwrap();
            p
        })
        .collect()
}

fn near_nyquist(_rate: u32, channels: usize, k: u64) -> Vec<Vec<f32>> {
    (0..channels)
        .map(|c| {
            let f = [0.45, 0.49, 0.4987][(c + k as usize) % 3];
            let ph = 0.37 * (c as f64 + 1.0);
            (0..FRAMES)
                .map(|n| (0.9 * sin(TAU * f * n as f64 + ph)) as f32)
                .collect()
        })
        .collect()
}

fn square(_rate: u32, channels: usize, k: u64) -> Vec<Vec<f32>> {
    (0..channels)
        .map(|c| {
            let period = [16usize, 7, 33][(c + k as usize) % 3];
            (0..FRAMES)
                .map(|n| {
                    if (n / (period / 2).max(1)).is_multiple_of(2) {
                        0.8
                    } else {
                        -0.8
                    }
                })
                .collect()
        })
        .collect()
}

fn impulses(_rate: u32, channels: usize, k: u64) -> Vec<Vec<f32>> {
    (0..channels)
        .map(|c| {
            let every = 997 + 13 * c + (k as usize % 7);
            (0..FRAMES)
                .map(|n| {
                    if n.is_multiple_of(every) {
                        if (n / every).is_multiple_of(2) {
                            1.0
                        } else {
                            -1.0
                        }
                    } else {
                        0.0
                    }
                })
                .collect()
        })
        .collect()
}

/// 全振幅の ±1 の交互（ナイキスト）。101 + c サンプルごとに向きを返す（補間の窓の中で大きく跳ねる）。
fn alternating(_rate: u32, channels: usize, _k: u64) -> Vec<Vec<f32>> {
    (0..channels)
        .map(|c| {
            let flip = 101 + c;
            (0..FRAMES)
                .map(|n| {
                    let s = if n % 2 == 0 { 1.0 } else { -1.0 };
                    if (n / flip) % 2 == 0 { s } else { -s }
                })
                .collect()
        })
        .collect()
}

/// 無音からの立ち上がり：1,500 フレームの無音のあと、全振幅の fs/4 の正弦と雑音を 500 フレーム（繰り返す）。
fn onsets(rate: u32, channels: usize, k: u64) -> Vec<Vec<f32>> {
    let n = noise(rate, channels, k + 1_000);
    (0..channels)
        .map(|c| {
            (0..FRAMES)
                .map(|i| {
                    if i % 2_000 < 1_500 {
                        0.0
                    } else {
                        (0.7 * sin(TAU * i as f64 / 4.0 + 0.785 + c as f64)) as f32 + 0.3 * n[c][i]
                    }
                })
                .collect()
        })
        .collect()
}

/// EBU Tech 3341 の 15〜19（`tests/audio_props.rs` の E19 と同じ形。フェードなし）を `gain_db` 上げたもの。
fn ebu(rate: u32, channels: usize, k: u64, gain_db: f64) -> Vec<Vec<f32>> {
    let cases = [
        (4.0, 0.5, 0.0),
        (4.0, 0.5, 45.0),
        (6.0, 0.5, 60.0),
        (8.0, 0.5, 67.5),
        (4.0, 1.41, 45.0),
    ];
    let g = kura_engine::math::db_to_gain(gain_db);
    let _ = rate;
    (0..channels)
        .map(|c| {
            let (div, amp, deg): (f64, f64, f64) = cases[(c + k as usize) % cases.len()];
            let ph = deg.to_radians();
            (0..FRAMES)
                .map(|n| (g * amp * sin(TAU * n as f64 / div + ph)).clamp(-1.0, 1.0) as f32)
                .collect()
        })
        .collect()
}

fn ebu6(rate: u32, channels: usize, k: u64) -> Vec<Vec<f32>> {
    ebu(rate, channels, k, 6.0)
}

fn ebu12(rate: u32, channels: usize, k: u64) -> Vec<Vec<f32>> {
    ebu(rate, channels, k, 12.0)
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

/// フィクスチャを読む（`from` からの `len` フレーム）。
fn fixture(name: &str, format: &str, from: usize, len: usize) -> Arc<Audio> {
    let bytes = std::fs::read(fixtures_dir().join(name)).unwrap();
    let (v, _) = CodecSet::pinned()
        .decode(
            &mut Cursor::new(bytes),
            format,
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap_or_else(|e| panic!("{name}: {e}"));
    let Value::Audio(a) = v else { panic!("{name}") };
    let n = a.frames().min(from + len);
    let from = from.min(n);
    let planes = (0..a.channels())
        .map(|c| {
            let mut p = vec![0f32; n - from];
            a.read(c, from as u64, &mut p).unwrap();
            p
        })
        .collect();
    audio(a.rate(), planes)
}

/// カーネルを作って全体を描く（操作の `apply` と同じカーネル。`Fix::FROZEN`）。
fn limit(p: &LimitParams, a: &Arc<Audio>) -> (Arc<Audio>, FixStats) {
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
    let k = LimitKernel::new(
        Arc::new(m),
        STATE_GRID,
        Arc::new(t),
        a.clone(),
        p.ceiling_db,
        Fix::FROZEN,
    )
    .unwrap();
    let Value::Audio(out) = render_all(&k, a.meta.clone(), &NoMonitor).unwrap() else {
        panic!()
    };
    (out, k.stats())
}

/// 1 つの信号の数え。
#[derive(Default)]
struct Tally {
    runs: u64,
    passes: [u64; FIX_PASSES + 2],
    lowered: u64,
    /// 上限との差の最大（dB。正なら超え）。
    worst: f64,
}

impl Tally {
    fn add(&mut self, name: &str, p: &LimitParams, out: &Audio, s: FixStats) {
        let m = loudness::measure(out, &NoMonitor).unwrap();
        let over = m.true_peak_db - p.ceiling_db;
        assert!(
            over <= 0.0,
            "{name} {p:?}：トゥルーピーク {} dBTP > 上限 {}",
            m.true_peak_db,
            p.ceiling_db
        );
        self.runs += 1;
        for (d, x) in self.passes.iter_mut().zip(s.passes) {
            *d += x;
        }
        self.lowered += s.lowered;
        if self.runs == 1 || over > self.worst {
            self.worst = over;
        }
    }
}

/// 合成の信号の 1 族を、すべての組で流す（レートとチャンネルは組の番号で回す）。`every` 組ごとに 1 つ（1 ならすべて）。
fn synth_family(name: &str, make: Synth, every: usize) -> Tally {
    let mut t = Tally::default();
    for (k, p) in grid().into_iter().enumerate() {
        if k % every != 0 {
            continue;
        }
        let rate = RATES[k % 3];
        let channels = 1 + (k / 3) % 3;
        let a = audio(rate, make(rate, channels, k as u64));
        let (out, s) = limit(&p, &a);
        t.add(name, &p, &out, s);
    }
    t
}

/// フィクスチャ（読んだままのレート・チャンネル。組ごとに読む位置をずらす）。
fn fixture_family(name: &str, format: &str, every: usize) -> Tally {
    let mut t = Tally::default();
    let whole = fixture(name, format, 0, usize::MAX);
    let n = whole.frames();
    for (k, p) in grid().into_iter().enumerate() {
        if k % every != 0 {
            continue;
        }
        let from = (k * 4_099) % n.saturating_sub(FRAMES).max(1);
        let a = fixture(name, format, from, FRAMES);
        let (out, s) = limit(&p, &a);
        t.add(name, &p, &out, s);
    }
    t
}

/// ふだんのテスト群で回す間引き（1 = すべての組。debug でも 1 つのテストが数秒）。
const EVERY: usize = 1;

#[test]
fn e56_noise() {
    synth_family("雑音", noise, EVERY);
}

#[test]
fn e56_near_nyquist() {
    synth_family("ナイキスト付近の正弦", near_nyquist, EVERY);
}

#[test]
fn e56_square() {
    synth_family("矩形", square, EVERY);
}

#[test]
fn e56_impulses() {
    synth_family("インパルス", impulses, EVERY);
}

#[test]
fn e56_alternating() {
    synth_family("±1 の交互", alternating, EVERY);
}

#[test]
fn e56_onsets() {
    synth_family("立ち上がり", onsets, EVERY);
}

#[test]
fn e56_ebu_3341_plus_6() {
    synth_family("EBU 3341 +6 dB", ebu6, EVERY);
}

#[test]
fn e56_ebu_3341_plus_12() {
    synth_family("EBU 3341 +12 dB", ebu12, EVERY);
}

#[test]
fn e56_fixture_sweep_16() {
    fixture_family("audio-src16.wav", "wav", EVERY);
}

#[test]
fn e56_fixture_sweep_24() {
    fixture_family("audio-src24.wav", "wav", EVERY);
}

#[test]
fn e56_fixture_mono() {
    fixture_family("audio-src-mono16.wav", "wav", EVERY);
}

#[test]
fn e56_fixture_vorbis_3ch() {
    fixture_family("ogg-vorbis-3ch.ogg", "ogg", EVERY);
}

/// 下げすぎない：定常の 1 kHz の正弦（48 kHz・ステレオ・上限を 6 dB 超える）は、release が落ち着いた後半のトゥルーピークが
/// 上限の −0.1 dB 以内（先読み・release・リンクを振る）。
#[test]
fn e56_steady_sine_stays_near_the_ceiling() {
    let rate = 48_000u32;
    let n = 24_000usize;
    for ceiling_db in [-1.0, 0.0, -12.0] {
        for lookahead_ms in [0.0, 5.0, 20.0] {
            for release_ms in [1.0, 100.0] {
                let amp = kura_engine::math::db_to_gain(ceiling_db + 6.0).min(1.0);
                let gain = if ceiling_db + 6.0 > 0.0 {
                    ceiling_db + 6.0
                } else {
                    0.0
                };
                let plane: Vec<f32> = (0..n)
                    .map(|i| (amp * sin(TAU * 1_000.0 * i as f64 / f64::from(rate))) as f32)
                    .collect();
                let a = audio(rate, vec![plane.clone(), plane]);
                let p = LimitParams {
                    ceiling_db,
                    input_gain_db: gain,
                    lookahead_ms,
                    release_ms,
                    link: 100.0,
                };
                let (out, _) = limit(&p, &a);
                let mut tail = vec![vec![0f32; n / 2]; 2];
                for (c, t) in tail.iter_mut().enumerate() {
                    out.read(c, (n / 2) as u64, t).unwrap();
                }
                let m = loudness::measure(&audio(rate, tail), &NoMonitor).unwrap();
                assert!(
                    m.true_peak_db <= ceiling_db && m.true_peak_db >= ceiling_db - 0.1,
                    "{p:?}：後半のトゥルーピーク {} dBTP",
                    m.true_peak_db
                );
            }
        }
    }
}

/// 計測：すべての組で、修正した回数の分布（カーネルの描画 × チャンネルごと）・まとめて下げたブロックの数・上限との差の最大・時間。
#[test]
#[ignore = "計測（--release -- --ignored --nocapture）"]
fn e56_statistics() {
    let families: [(&str, Synth); 8] = [
        ("雑音", noise),
        ("ナイキスト付近", near_nyquist),
        ("矩形", square),
        ("インパルス", impulses),
        ("±1 の交互", alternating),
        ("立ち上がり", onsets),
        ("EBU +6 dB", ebu6),
        ("EBU +12 dB", ebu12),
    ];
    eprintln!(
        "| 信号 | 組 | 修正した回数 0/1/2/3/4+ | まとめて下げた | 上限との差の最大 dB | 秒 |"
    );
    eprintln!("|---|---|---|---|---|---|");
    let print = |name: &str, t: &Tally, secs: f64| {
        let four: u64 = t.passes[4..].iter().sum();
        eprintln!(
            "| {name} | {} | {}/{}/{}/{}/{four} | {} | {:.5} | {secs:.1} |",
            t.runs, t.passes[0], t.passes[1], t.passes[2], t.passes[3], t.lowered, t.worst
        );
    };
    for (name, make) in families {
        let at = std::time::Instant::now();
        let t = synth_family(name, make, 1);
        print(name, &t, at.elapsed().as_secs_f64());
    }
    for (name, format) in [
        ("audio-src16.wav", "wav"),
        ("audio-src24.wav", "wav"),
        ("audio-src-mono16.wav", "wav"),
        ("ogg-vorbis-3ch.ogg", "ogg"),
    ] {
        let at = std::time::Instant::now();
        let t = fixture_family(name, format, 1);
        print(name, &t, at.elapsed().as_secs_f64());
    }
}
