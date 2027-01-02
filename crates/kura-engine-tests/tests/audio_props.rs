//! 段 6 の音声の受け入れテスト（docs/editing.md §17 の E16〜E20）。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::Cursor;
use std::sync::Arc;

use kura_engine::analysis::loudness;
use kura_engine::audio::AudioKernel;
use kura_engine::codec::CodecSet;
use kura_engine::testgen::{InputGen, MetaGen};
use kura_engine::value::{Audio, AudioMeta, LoopRange, Marker};
use kura_engine::{Engine, Limits, NoMonitor, Value};
use kura_test_support::testing::render_value;
use proptest::prelude::*;
use serde_json::json;

fn op(id: &str, params: serde_json::Value, input: Value) -> Value {
    render_value(id, 1, params, input).unwrap_or_else(|e| panic!("{id}: {e}"))
}

fn audio(v: &Value) -> &Arc<Audio> {
    match v {
        Value::Audio(a) => a,
        _ => panic!("音声ではありません"),
    }
}

fn noise(rate: u32, channels: u16, frames: u64, seed: u64) -> Value {
    InputGen::AudioNoise {
        rate,
        channels,
        frames,
        seed,
    }
    .generate()
    .unwrap()
}

/// ループ点とマーカー付きの雑音。
fn noise_with_meta(frames: u64) -> Value {
    InputGen::WithMeta {
        base: Box::new(InputGen::AudioNoise {
            rate: 44_100,
            channels: 2,
            frames,
            seed: 5,
        }),
        meta: MetaGen {
            loop_range: Some(LoopRange {
                start: frames / 4,
                end: frames * 3 / 4,
            }),
            markers: vec![(frames / 3, "a".into()), (frames / 2, "b".into())],
            ..MetaGen::default()
        },
    }
    .generate()
    .unwrap()
}

fn trim(v: Value, start: u64, end: u64) -> Value {
    op("audio.trim", json!({ "start": start, "end": end }), v)
}

/// イコライザの性質テストのレート（M17 段 9）。
const EQ_RATES: [u32; 7] = [8_000, 22_050, 44_100, 48_000, 96_000, 192_000, 768_000];

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// M17 段 9：ランダムなイコライザの引数（`random_eq_params`：24 本・2 次の段の数 48 の前後・10 Hz と 30 kHz の端・Q の端・
    /// すべての傾き・M/S・L・R・オフ）を、8〜768 kHz・1〜3 チャンネルの雑音（ときどき NaN・±∞ を混ぜる）に適用すると、
    /// 読み込み・推論が拒否するか、描いた値が有限（利得の上限から f32 にあふれえない大きさなら。NaN にはならない）で、カーネルを
    /// 2 つの区切り・組を一度に描く API・単独の区間で描いても実行器の描画とビット一致する（E18。`testing::eq_args::check_eq`）。
    /// 位相は 3 回に 1 回が直線（帯域を広げないので、FIR が長さの上限に届くものも出る）。
    #[test]
    fn eq_random_params_render_finite_and_chunk_independent(
        seed in any::<u64>(),
        rate in 0usize..EQ_RATES.len(),
        channels in 1u16..=3,
        frames in 0u64..3_000,
        a in 0usize..16,
        b in 0usize..16,
        start in 0u64..3_000,
        len in 0u64..3_000,
        broken in 0u8..4,
    ) {
        use kura_test_support::testing::eq_args::{EQ_CHUNKS, check_eq};
        use kura_test_support::testing::region::random_eq_params;
        let mut r = kura_engine::determinism::rng(seed);
        let params = random_eq_params(&mut r);
        let rate = EQ_RATES[rate];
        let base = InputGen::AudioNoise { rate, channels, frames, seed };
        let input = if broken == 0 && frames > 0 {
            use kura_engine::testgen::NonFiniteSample;
            InputGen::NonFinite {
                base: Box::new(base),
                at: vec![
                    (0, frames / 2, NonFiniteSample::Nan),
                    (channels - 1, frames - 1, NonFiniteSample::NegInf),
                ],
            }
        } else {
            base
        }
        .generate()
        .unwrap();
        let engine = Engine::new().unwrap();
        let got = check_eq(
            &engine,
            &params,
            &input,
            [EQ_CHUNKS[a], EQ_CHUNKS[b]],
            (start, start + len),
            None,
        );
        if let Err(e) = got {
            prop_assert!(false, "{e}\n{params}");
        }
    }
}

/// 上の性質テストの乱数（`random_eq_params`）が、凍結した上限の前後と描き方のすべてに届く：24 本・25 本（拒否する）・
/// 2 次の段の数 47・48・49（49 は拒否する）・10 Hz と 30 kHz・最小位相と直線位相・M/S。
#[test]
fn random_eq_params_reach_the_frozen_limits() {
    use kura_engine::ops::audio::eq::{EqParams, MAX_BANDS, MAX_SECTIONS, bands_out_of_range};
    use kura_test_support::testing::region::random_eq_params;
    let mut r = kura_engine::determinism::rng(0x0E9_11A1);
    let (mut bands24, mut bands25, mut s47, mut s48, mut s49) = (0, 0, 0, 0, 0);
    let (mut f10, mut f30k, mut linear, mut minimum, mut ms, mut refused) = (0, 0, 0, 0, 0, 0);
    for _ in 0..2_000 {
        let p = random_eq_params(&mut r);
        let list = p["bands"].as_array().unwrap();
        match list.len() {
            n if n == MAX_BANDS => bands24 += 1,
            n if n == MAX_BANDS + 1 => bands25 += 1,
            _ => {}
        }
        if bands_out_of_range(&p["bands"], true) {
            refused += 1;
        }
        let Ok(parsed) = serde_json::from_value::<EqParams>(p.clone()) else {
            continue;
        };
        let sections: usize = parsed
            .bands
            .iter()
            .filter(|b| b.enabled)
            .map(|b| b.sections())
            .sum();
        match sections {
            n if n == MAX_SECTIONS - 1 => s47 += 1,
            n if n == MAX_SECTIONS => s48 += 1,
            n if n == MAX_SECTIONS + 1 => s49 += 1,
            _ => {}
        }
        f10 += parsed.bands.iter().filter(|b| b.freq == 10.0).count();
        f30k += parsed.bands.iter().filter(|b| b.freq == 30_000.0).count();
        ms += parsed
            .bands
            .iter()
            .filter(|b| {
                matches!(
                    b.channel,
                    kura_engine::ops::audio::eq::BandChannel::Mid
                        | kura_engine::ops::audio::eq::BandChannel::Side
                )
            })
            .count();
        match parsed.phase {
            kura_engine::ops::audio::eq::Phase::Linear => linear += 1,
            kura_engine::ops::audio::eq::Phase::Minimum => minimum += 1,
        }
    }
    for (what, n) in [
        ("24 本", bands24),
        ("25 本", bands25),
        ("47 段", s47),
        ("48 段", s48),
        ("49 段", s49),
        ("10 Hz", f10),
        ("30 kHz", f30k),
        ("直線位相", linear),
        ("最小位相", minimum),
        ("M/S", ms),
        ("範囲の外", refused),
    ] {
        assert!(n > 0, "{what} に届きません");
    }
}

/// 動きの項目（M18 段 4）：許す箇所（`audio.eq` v2）は `null` を動きなしとして読み、許さない部分（凍結した v1 の契約：
/// `audio.eq_state` v1・コンプのサイドチェーン）は `null` も拒否する。動かせない型の動きは拒否する。
#[test]
fn dynamic_key_is_refused_where_not_allowed() {
    use kura_engine::ops::audio::eq::bands_out_of_range;
    use serde_json::json;
    let bell = |d: Option<serde_json::Value>| match d {
        Some(d) => json!([{ "type": "bell", "freq": 1000.0, "dynamic": d }]),
        None => json!([{ "type": "bell", "freq": 1000.0 }]),
    };
    let none = bell(None);
    let some = bell(Some(json!({ "rangeDb": -6.0 })));
    let null = bell(Some(serde_json::Value::Null));
    assert!(!bands_out_of_range(&none, false) && !bands_out_of_range(&none, true));
    assert!(!bands_out_of_range(&some, true) && bands_out_of_range(&some, false));
    assert!(!bands_out_of_range(&null, true) && bands_out_of_range(&null, false));
    let cut = |d: serde_json::Value| json!([{ "type": "lowCut", "freq": 100.0, "dynamic": d }]);
    assert!(bands_out_of_range(&cut(json!({ "rangeDb": -6.0 })), true));
    assert!(!bands_out_of_range(&cut(serde_json::Value::Null), true));
}

/// ランダムな音声（ChaCha8）：雑音・ナイキスト付近の正弦・矩形・インパルス・全振幅の交互・無音からの立ち上がりのどれかを、
/// 振幅 `amp` で。
fn random_planes(
    r: &mut rand_chacha::ChaCha8Rng,
    rate: u32,
    channels: usize,
    frames: usize,
    amp: f64,
) -> Vec<Vec<f32>> {
    use kura_test_support::testing::region::below;
    let kind = below(r, 6);
    let tau = 2.0 * std::f64::consts::PI;
    (0..channels)
        .map(|c| {
            let f = [0.45, 0.49, 0.4987][(c + kind as usize) % 3];
            let period = 3 + below(r, 60) as usize;
            let ph = 0.37 * (c as f64 + 1.0);
            let _ = rate;
            (0..frames)
                .map(|n| {
                    let noise = below(r, 2_000_001) as f64 / 1_000_000.0 - 1.0;
                    let x = match kind {
                        0 => noise,
                        1 => kura_engine::math::sin(tau * f * n as f64 + ph),
                        2 => {
                            if (n / period).is_multiple_of(2) {
                                1.0
                            } else {
                                -1.0
                            }
                        }
                        3 => {
                            if n % (period * 7) == c {
                                1.0
                            } else {
                                0.0
                            }
                        }
                        4 => {
                            if n % 2 == 0 {
                                1.0
                            } else {
                                -1.0
                            }
                        }
                        _ => {
                            if n % 1_500 < 1_000 {
                                0.0
                            } else {
                                noise
                            }
                        }
                    };
                    (amp * x) as f32
                })
                .collect()
        })
        .collect()
}

fn audio_value(rate: u32, planes: Vec<Vec<f32>>) -> Value {
    Value::Audio(Arc::new(
        Audio::new(
            rate,
            planes.into_iter().map(Arc::new).collect(),
            AudioMeta::default(),
        )
        .unwrap(),
    ))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(36))]

    /// M18 段 6：ランダムなダイナミクスの引数（コンプ・リミッターは凍結した範囲の中で端を多めに
    /// （`testing::dyn_args::random_compress_params`・`random_limit_params`）、イコライザは動くバンドを含む
    /// `random_eq_params`）を、8〜768 kHz・1〜3 チャンネルの雑音（ときどき NaN・−∞ を混ぜる）に適用すると、コンプ・リミッターは
    /// 拒否せず、どれも描いた値が有限で、新しいエンジンで描き直しても同じ（決定的）で、カーネルを 2 つの区切り・組を一度に描く API・
    /// 単独の区間で描いても実行器の描画とビット一致し（E18）、圧縮量の系列が有限でコンプ・リミッターは 0 以下
    /// （`testing::dyn_args::check_dyn`）。リミッターの区切りは 256 フレーム以上（区間ごとに覆うブロックを修正し直すので、
    /// デバッグのビルドで 1 フレームずつは重い。1 フレームずつはファズの `dyn_args` が見る）。
    #[test]
    fn dynamics_random_params_render_finite_and_chunk_independent(
        seed in any::<u64>(),
        which in 0u8..3,
        rate in 0usize..EQ_RATES.len(),
        channels in 1u16..=3,
        frames in 0u64..2_500,
        a in 0usize..16,
        b in 0usize..16,
        start in 0u64..2_500,
        len in 0u64..2_500,
        broken in 0u8..4,
    ) {
        use kura_test_support::testing::dyn_args::{
            DynOp, DynOutcome, check_dyn, random_compress_params, random_limit_params,
        };
        use kura_test_support::testing::eq_args::EQ_CHUNKS;
        use kura_test_support::testing::region::random_eq_params;
        let mut r = kura_engine::determinism::rng(seed);
        let op = DynOp::of(which);
        let params = match op {
            DynOp::Compress => random_compress_params(&mut r),
            DynOp::Limit => random_limit_params(&mut r),
            DynOp::Eq => random_eq_params(&mut r),
        };
        let rate = EQ_RATES[rate];
        let base = InputGen::AudioNoise { rate, channels, frames, seed };
        let input = if broken == 0 && frames > 0 {
            use kura_engine::testgen::NonFiniteSample;
            InputGen::NonFinite {
                base: Box::new(base),
                at: vec![
                    (0, frames / 2, NonFiniteSample::Nan),
                    (channels - 1, frames - 1, NonFiniteSample::NegInf),
                ],
            }
        } else {
            base
        }
        .generate()
        .unwrap();
        let least = if op == DynOp::Limit { 256 } else { 1 };
        let engine = Engine::new().unwrap();
        let got = check_dyn(
            &engine,
            op,
            &params,
            &input,
            [EQ_CHUNKS[a].max(least), EQ_CHUNKS[b].max(least)],
            (start, start + len),
            None,
        );
        match got {
            Err(e) => prop_assert!(false, "{e}\n{params}"),
            Ok(DynOutcome::Refused) => {
                prop_assert!(op == DynOp::Eq, "範囲の中の引数を拒否しました：{params}");
            }
            Ok(_) => {}
        }
    }

    /// M18 段 6：コンプの圧縮量（表示だけの系列 −y）は、ランダムな引数・ランダムな大きさ（−80〜+20 dBFS）の音でいつも有限で
    /// 0 以下、−range 以上。出力の利得 0 dB で、音のピークがニーの下端（しきい値 − ニー/2）より十分小さい（6 dB と、
    /// サイドチェーンのフィルタが持ち上げうる量）なら、圧縮量はどこでも 0 で、出力は入力とビット一致する（利得 g = 1
    /// ちょうどで、mix·x + (1 − mix)·x は f64 で x から 2^−52·|x| 程度しか離れず、f32 に丸めると x に戻る）。M/S のステレオは
    /// L・R → M・S → L・R の往復（M = (L+R)·0.5・S = (L−R)·0.5、L = M + S・R = M − S）を f64 で通る。f32 の L・R の指数の差が
    /// 29 以内なら和・差は f64 でちょうどなので M + S = L・M − S = R もちょうどで、やはり一致する。差が大きいと和・差が丸まり
    /// 小さいほうのチャンネルが大きくずれうる（一致を保証しない）が、`random_planes` の値どうしの比は 2^20 ほどまで（雑音は
    /// 10⁻⁶ 刻み・正弦・矩形・インパルス・0）なので、ここでは M/S もビット一致を求める。
    #[test]
    fn compress_reduction_is_nonpositive_and_zero_below_the_knee(
        seed in any::<u64>(),
        rate in 0usize..EQ_RATES.len(),
        channels in 1usize..=3,
        frames in 1usize..2_500,
        loud in 0u64..1_001,
    ) {
        use kura_test_support::testing::dyn_args::{DynOp, random_compress_params, render_kernel};
        let mut r = kura_engine::determinism::rng(seed);
        let mut params = random_compress_params(&mut r);
        let rate = EQ_RATES[rate];
        let range = params["rangeDb"].as_f64().unwrap();
        let check_series = |series: &[Vec<f32>], quiet: bool, params: &serde_json::Value| -> Result<(), TestCaseError> {
            for (i, s) in series.iter().enumerate() {
                for (k, v) in s.iter().enumerate() {
                    prop_assert!(v.is_finite() && *v <= 0.0 && *v >= -(range as f32),
                        "系列 {i}・フレーム {k}：圧縮量 {v}（range {range}）\n{params}");
                    if quiet {
                        prop_assert!(*v == 0.0, "系列 {i}・フレーム {k}：ニーより下で圧縮量 {v}\n{params}");
                    }
                }
            }
            Ok(())
        };
        // 大きな音：−80〜+20 dBFS
        let amp = kura_engine::math::db_to_gain(-80.0 + loud as f64 / 10.0);
        let input = audio_value(rate, random_planes(&mut r, rate, channels, frames, amp));
        let (_, series) = render_kernel(DynOp::Compress, &params, &input).unwrap();
        check_series(&series, false, &params)?;
        // ニーの下端より十分小さい音（出力の利得 0 dB）
        params["gainDb"] = serde_json::json!(0.0);
        if params["mix"].as_f64() == Some(0.0) {
            params["mix"] = serde_json::json!(100.0);
        }
        let threshold = params["thresholdDb"].as_f64().unwrap();
        let knee = params["kneeDb"].as_f64().unwrap();
        // サイドチェーンが持ち上げうる量：正の利得・シェルフの肩のこぶ（20·log10(2Q)）・段ごとの時間領域の行き過ぎ 12 dB
        let boost: f64 = params["sidechain"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| {
                let kind = b["type"].as_str().unwrap();
                let sections = if kind.ends_with("Cut") {
                    let order = (b["slope"].as_u64().unwrap() / 6).max(1);
                    order / 2 + order % 2
                } else {
                    1
                };
                let gain = if kind.ends_with("Cut") { 0.0 } else { kura_engine::math::max(b["gainDb"].as_f64().unwrap(), 0.0) };
                let hump = if kind.ends_with("Shelf") {
                    kura_engine::math::gain_to_db(kura_engine::math::max(2.0 * b["q"].as_f64().unwrap(), 1.0))
                } else {
                    0.0
                };
                gain + hump + 12.0 * sections as f64
            })
            .sum();
        let quiet_db = threshold - knee / 2.0 - 6.0 - boost;
        let amp = kura_engine::math::db_to_gain(quiet_db);
        let planes = random_planes(&mut r, rate, channels, frames, amp);
        let input = audio_value(rate, planes.clone());
        let (out, series) = render_kernel(DynOp::Compress, &params, &input).unwrap();
        check_series(&series, true, &params)?;
        for (c, (x, y)) in planes.iter().zip(&out).enumerate() {
            for (k, (x, y)) in x.iter().zip(y).enumerate() {
                prop_assert!(
                    x.to_bits() == y.to_bits(),
                    "チャンネル {c}・フレーム {k}：ニーより下で {x} が {y} になりました（{quiet_db:.1} dB）\n{params}"
                );
            }
        }
    }

    /// M18 段 6：ランダムなリミッターの引数（凍結した範囲の中で端を多めに。`testing::dyn_args::random_limit_params`）・
    /// ランダムな音（雑音・ナイキスト付近の正弦・矩形・インパルス・全振幅の交互・無音からの立ち上がり。上限の −6〜+30 dB）・
    /// 8〜192 kHz・1〜3 チャンネルで、出力のトゥルーピーク（ラウドネスの計測 `loudness::measure`）が上限を超えない。
    /// E56（`tests/limiter.rs`）は決まった格子の引数とコーパスで、こちらは ChaCha8 のシードでランダムに。凍結した規約
    /// （§18.8・`ops::audio::limit`）は「修正が収まったブロックは上限以下。回数の上限で収まらずにまとめて下げたブロックは、
    /// 内の窓は上限以下で、境をまたぐ窓は理論の規約がない」なので、超えたときは素朴な参照（`testing::limiter::reference`。
    /// カーネルとビット一致する）でまとめて下げたブロックがあったかを見て、なければエラーとする（E56 のコーパスでも、ここの 3,000 例
    /// でも、まとめて下げたブロックで超えた例はまだない）。
    #[test]
    fn limit_random_params_keep_the_true_peak_under_the_ceiling(
        seed in any::<u64>(),
        rate in 0usize..6,
        channels in 1usize..=3,
        frames in 1usize..6_000,
        over in 0u64..361,
    ) {
        use kura_test_support::testing::dyn_args::{DynOp, random_limit_params, render_kernel};
        let mut r = kura_engine::determinism::rng(seed);
        let params = random_limit_params(&mut r);
        let rate = EQ_RATES[rate];
        let ceiling = params["ceilingDb"].as_f64().unwrap();
        let amp = kura_engine::math::db_to_gain(ceiling - 6.0 + over as f64 / 10.0);
        let input = audio_value(rate, random_planes(&mut r, rate, channels, frames, amp));
        let (out, _) = render_kernel(DynOp::Limit, &params, &input).unwrap();
        let Value::Audio(out) = audio_value(rate, out) else { unreachable!() };
        let m = loudness::measure(&out, &NoMonitor).unwrap();
        if m.true_peak_db > ceiling {
            use kura_engine::audio::limiter::Fix;
            use kura_engine::ops::audio::limit::LimitParams;
            let p: LimitParams = serde_json::from_value(params.clone()).unwrap();
            let Value::Audio(a) = &input else { unreachable!() };
            let want = kura_test_support::testing::limiter::reference(&p, a, Fix::FROZEN.block, Fix::FROZEN.passes).unwrap();
            prop_assert!(
                want.lowered > 0,
                "トゥルーピーク {} dBTP > 上限 {ceiling}（まとめて下げたブロックなし。{rate} Hz・{channels} チャンネル・{frames} フレーム・振幅 {amp}）\n{params}",
                m.true_peak_db
            );
        }
    }

    /// M18 段 6：動く EQ（`audio.eq` v2）で幅 0 の動き（ほかの項目はランダム）を持つバンドは、動きを外したバンドとビット一致
    /// する（幅 0 は動くバンドではない（`Band::is_dynamic`）ので、推論の扱いで動きを捨て、静的なバンドと同じ段・同じカーネルになる。
    /// 動きのある 0 dB のベル・シェルフも、幅 0 なら静的な 0 dB と同じく段を作らない）。ほかのバンドの動き（`random_eq_params`
    /// が足す）はそのまま残すので、動くバンドのある組（`DynEqMachine`）の中の静的なバンドとしても照合する。拒否する引数は両方が拒否する。
    #[test]
    fn eq_dynamic_range_zero_is_the_static_eq(
        seed in any::<u64>(),
        rate in 0usize..EQ_RATES.len(),
        channels in 1u16..=3,
        frames in 0u64..2_500,
    ) {
        let (moved, still) = eq_with_dynamics(seed, |_| 0.0);
        let input = InputGen::AudioNoise { rate: EQ_RATES[rate], channels, frames, seed }
            .generate()
            .unwrap();
        let a = kura_test_support::testing::render_value("audio.eq", 2, moved.clone(), input.clone());
        let b = kura_test_support::testing::render_value("audio.eq", 2, still.clone(), input);
        match (a, b) {
            (Ok(a), Ok(b)) => prop_assert!(same_bits(&a, &b), "幅 0 の動きで値が変わりました\n{moved}\n{still}"),
            (Err(_), Err(_)) => {}
            (a, b) => prop_assert!(false, "片方だけ拒否しました：{:?} / {:?}\n{moved}", a.err(), b.err()),
        }
    }

    /// M18 段 6：幅が 0 でなくても刻みの半分（Δ/2 = 0.025 dB）より小さい動き（段の数 0。いつも段 k = 0 の「動いていない
    /// ときの段」で描く）を持つバンドは、動きを外したバンドと同じ値になる。0 dB でないバンドはビット一致する（段 0 の係数は
    /// 静的なバンドと同じ設計そのもの）。
    ///
    /// 0 dB のバンドはビット一致しない（調べたこと）：静的な 0 dB のベル・シェルフは段を作らない（`Band::is_inert`）が、
    /// 動くバンドは動いていないときも 0 dB で設計した段（`biquad::peaking`・`shelf`）を流す。0 dB の段は数学では恒等だが、
    /// 極（a）と零点（b）を別の式（ベルは閉じた形と平方根、シェルフは 48 点の最小二乗）で求めるので b と a が数 ulp 違い
    /// （例：b1 = −1.8612680450847339・a1 = −1.8612680450847336）、f64 の丸めの桁の差が出る。f32 に戻すとふつうは消えるが、
    /// ときどき丸めの境を越える（release の 3,000 例で、0 dB の動くバンドを含む 452 例のうち 39 例）。越えたサンプルは 1 ulp
    /// 変わる（0.027251102 と 0.027251104 の例。サンプルの大きさの 2^−23 ほど）。後ろのバンドが深く削った小さな出力では相対で
    /// 大きく見える（出力のピークに対して 1.8 倍の例もある）が、差の絶対値は入力の大きさに比べて f64 の丸めの桁（3.7·10⁻¹⁴
    /// 以下。振幅 1 の雑音に対して約 −270 dB）。そこで 0 dB の動くバンドがあるときだけ、サンプルごとに、差をサンプルの大きさの
    /// 2^−22（2 ulp）か、入力・出力のピークの大きいほうの 2^−30（約 −180 dB）の大きいほうまで許す。
    #[test]
    fn eq_dynamic_band_that_never_moves(
        seed in any::<u64>(),
        rate in 0usize..EQ_RATES.len(),
        channels in 1u16..=3,
        frames in 0u64..2_500,
    ) {
        use kura_engine::math::max;
        use kura_test_support::testing::region::below;
        let (mut moved, mut still) = eq_with_dynamics(seed, |r| {
            let x = 0.001 + below(r, 24) as f64 / 1_000.0;
            if below(r, 2) == 0 { x } else { -x }
        });
        // 幅が 0 でない動きは直線位相では拒否する（§18.8）ので、最小位相で照合する
        moved["phase"] = json!("minimum");
        still["phase"] = json!("minimum");
        let input = InputGen::AudioNoise { rate: EQ_RATES[rate], channels, frames, seed }
            .generate()
            .unwrap();
        let peak = |planes: &[Arc<Vec<f32>>]| {
            planes.iter().flat_map(|p| p.iter()).filter(|x| x.is_finite()).fold(0.0f64, |m, x| kura_engine::math::max(m, f64::from(x.abs())))
        };
        let in_peak = peak(&audio(&input).to_planes().unwrap());
        let a = kura_test_support::testing::render_value("audio.eq", 2, moved.clone(), input.clone());
        let b = kura_test_support::testing::render_value("audio.eq", 2, still.clone(), input);
        // 動いていないときも 0 dB の段を流すバンド（オンで、動きがあって利得が 0 dB）
        let zero_db = moved["bands"].as_array().unwrap().iter().any(|b| {
            b.get("dynamic").is_some() && b["enabled"] != json!(false) && b["gainDb"].as_f64() == Some(0.0)
        });
        match (a, b) {
            (Ok(a), Ok(b)) if !zero_db => {
                prop_assert!(same_bits(&a, &b), "動かない動きで値が変わりました\n{moved}\n{still}");
            }
            (Ok(a), Ok(b)) => {
                let (a, b) = (audio(&a).to_planes().unwrap(), audio(&b).to_planes().unwrap());
                // 入力・出力のピークの大きいほうの 2^−30（小さなサンプルの床）と、サンプルの大きさの 2^−22（丸めの境を越えた 1 ulp）
                let floor = max(max(in_peak, peak(&a)), peak(&b)) / 1_073_741_824.0;
                for (c, (x, y)) in a.iter().zip(b.iter()).enumerate() {
                    for (k, (x, y)) in x.iter().zip(y.iter()).enumerate() {
                        let size = max(f64::from(x.abs()), f64::from(y.abs()));
                        let tol = max(floor, size / 4_194_304.0);
                        let ok = x.to_bits() == y.to_bits()
                            || (x.is_finite() && y.is_finite() && (f64::from(*x) - f64::from(*y)).abs() <= tol)
                            || (!x.is_finite() && !y.is_finite());
                        prop_assert!(ok, "チャンネル {c}・フレーム {k}：動かない動きで {y} が {x} になりました\n{moved}\n{still}");
                    }
                }
            }
            (Err(_), Err(_)) => {}
            (a, b) => prop_assert!(false, "片方だけ拒否しました：{:?} / {:?}\n{moved}", a.err(), b.err()),
        }
    }
}

/// 2 つの音声の値がビット一致する（形と、すべてのサンプルの f32 のビット。`==` は −0 と +0 を区別しないので使わない）。
fn same_bits(a: &Value, b: &Value) -> bool {
    let (a, b) = (audio(a), audio(b));
    if (a.rate(), a.channels(), a.frames()) != (b.rate(), b.channels(), b.frames()) {
        return false;
    }
    let (a, b) = (a.to_planes().unwrap(), b.to_planes().unwrap());
    a.iter().zip(&b).all(|(x, y)| {
        x.len() == y.len()
            && x.iter()
                .zip(y.iter())
                .all(|(u, v)| u.to_bits() == v.to_bits())
    })
}

/// `random_eq_params` の引数（シード `seed`）のベル・シェルフの半分ほどに、幅を `range(乱数)` にした動き（ほかの項目は範囲の中で
/// ランダム）を付けたものと、そのバンドから動きを外したもの（ほかのバンドの動きは両方に残す）。
fn eq_with_dynamics(
    seed: u64,
    range: impl Fn(&mut rand_chacha::ChaCha8Rng) -> f64,
) -> (serde_json::Value, serde_json::Value) {
    use kura_test_support::testing::region::{below, random_eq_params};
    let mut r = kura_engine::determinism::rng(seed);
    let mut moved = random_eq_params(&mut r);
    let mut still = moved.clone();
    let n = moved["bands"].as_array().map_or(0, Vec::len);
    for i in 0..n {
        let kind = moved["bands"][i]["type"].as_str().unwrap_or("");
        if !matches!(kind, "bell" | "lowShelf" | "highShelf") || below(&mut r, 2) == 0 {
            continue;
        }
        let d = json!({
            "thresholdDb": -(below(&mut r, 61) as f64),
            "rangeDb": range(&mut r),
            "attackMs": 0.1 + below(&mut r, 2_500) as f64 / 10.0,
            "releaseMs": 10.0 + below(&mut r, 2_491) as f64,
            "ratio": 1.0 + below(&mut r, 100) as f64 * 0.99,
        });
        moved["bands"][i]["dynamic"] = d;
        if let Some(o) = still["bands"][i].as_object_mut() {
            o.remove("dynamic");
        }
        // 4 本に 1 本は 0 dB（静的な 0 dB のバンドは段を作らないが、動くバンドは 0 dB の段を流す）
        if below(&mut r, 4) == 0 {
            moved["bands"][i]["gainDb"] = json!(0.0);
            still["bands"][i]["gainDb"] = json!(0.0);
        }
    }
    (moved, still)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// E16：音声のトリムを 2 回するのは、合成した 1 回のトリムと同じ（ループ点・マーカーの写像方法も含めて）。
    #[test]
    fn e16_trim_composes(n in 8u64..3_000, a in 0u64..1_000, b in 0u64..1_000, c in 0u64..1_000, d in 0u64..1_000) {
        let (a1, b1) = (a % n, b % n);
        prop_assume!(a1 < b1);
        let len = b1 - a1;
        let (a2, b2) = (c % len, d % (len + 1));
        prop_assume!(a2 < b2);
        let input = noise_with_meta(n);
        let twice = trim(trim(input.clone(), a1, b1), a2, b2);
        let once = trim(input, a1 + a2, a1 + b2);
        prop_assert_eq!(audio(&twice).frames() as u64, b2 - a2);
        prop_assert_eq!(&twice, &once);
    }
}

/// 整数の格子に乗った音声（`bits` ビット）。
fn on_grid(bits: u32, channels: usize, frames: usize, seed: u64) -> Value {
    let scale = f64::from(1u32 << (bits - 1));
    let mut planes = Vec::new();
    let mut state = seed;
    for _ in 0..channels {
        let mut p = Vec::with_capacity(frames);
        for _ in 0..frames {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let range = 1u64 << bits;
            let q = (state >> 11) % range;
            let v = q as f64 - scale;
            p.push((v / scale) as f32);
        }
        planes.push(Arc::new(p));
    }
    Value::Audio(Arc::new(
        Audio::new(48_000, planes, AudioMeta::default()).unwrap(),
    ))
}

fn encode(v: &Value, format: &'static str, opts: serde_json::Value) -> Vec<u8> {
    CodecSet::pinned()
        .encode_bytes(v, format, &opts, &NoMonitor)
        .unwrap_or_else(|e| panic!("{format}: {e}"))
        .0
}

fn decode(bytes: &[u8], format: &str) -> Value {
    CodecSet::pinned()
        .decode(
            &mut Cursor::new(bytes.to_vec()),
            format,
            &Default::default(),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap_or_else(|e| panic!("{format}: {e}"))
        .0
}

/// E17：ゲイン 0dB と長さ 0 のフェードは何も変えない。
#[test]
fn e17_identity_ops() {
    let input = noise_with_meta(5_000);
    assert_eq!(op("audio.gain", json!({ "db": 0.0 }), input.clone()), input);
    assert_eq!(
        op(
            "audio.fade",
            json!({ "fadeIn": 0, "fadeOut": 0, "curve": "linear" }),
            input.clone()
        ),
        input
    );
    assert_eq!(
        op(
            "audio.fade",
            json!({ "fadeIn": 0, "fadeOut": 0, "curve": "equalPower" }),
            input.clone()
        ),
        input
    );
}

/// E17：int16・int24 → f32 → 元のビット数の往復はビット一致（WAV・AIFF・FLAC）。
#[test]
fn e17_integer_round_trips() {
    for format in ["wav", "aiff", "flac"] {
        for bits in [16u32, 24] {
            for channels in [1usize, 2, 6] {
                let v = on_grid(
                    bits,
                    channels,
                    10_007,
                    u64::from(bits) * 7 + channels as u64,
                );
                let first = encode(&v, format, json!({ "bits": bits }));
                let back = decode(&first, format);
                assert_eq!(
                    audio(&back).to_planes().unwrap(),
                    audio(&v).to_planes().unwrap(),
                    "{format} {bits} ビット {channels}ch"
                );
                let again = encode(&back, format, json!({ "bits": bits }));
                assert_eq!(
                    first, again,
                    "{format} {bits} ビット {channels}ch の書き直し"
                );
            }
        }
    }
}

/// E18 の例を 1 つずつカーネルと apply で描く：(操作, 例の名前, 入力, apply の結果と警告, カーネルとカーネルを作ったときの警告)。
/// 持ち上げ（フレームの列の各フレームに適用する）は実行器が行うので、その例だけは apply を直に呼べない（スキップする）。
/// ほかは入力の種類によらず apply し、出力が音声ならカーネルを求める（音声以外から音声を出す操作もテスト群に掛ける）。
/// 音声を出すのにカーネル（`Op::audio_kernel`）を返さない操作は失敗にする（カーネルを書き忘れた操作がテスト群から抜けないように）。
fn for_each_audio_example(
    mut f: impl FnMut(
        &str,
        &str,
        &[Value],
        &Arc<Audio>,
        &[kura_engine::Issue],
        &dyn AudioKernel,
        &[kura_engine::Issue],
    ),
) -> usize {
    let engine = stateful_engine();
    let mut checked = 0;
    for op in engine.registry().all() {
        for ex in op.examples().unwrap() {
            let inputs: Vec<Value> = ex.inputs.iter().map(|g| g.generate().unwrap()).collect();
            let lifted = op.signature().lift != kura_engine::op::Lift::None
                && inputs.iter().any(|v| matches!(v, Value::Frames(_)));
            if lifted {
                continue;
            }
            let refs: Vec<&Value> = inputs.iter().collect();
            let params = op.parse(&ex.params).unwrap();
            let limits = Limits::default();
            let mut cx =
                kura_engine::op::ApplyCx::new(&NoMonitor, &limits, 0, kura_engine::doc::RULES);
            let whole = op.apply(params.as_ref(), &refs, &mut cx).unwrap().value;
            let Value::Audio(whole) = &whole else {
                continue;
            };
            let mut kcx =
                kura_engine::op::ApplyCx::new(&NoMonitor, &limits, 0, kura_engine::doc::RULES);
            let Some(kernel) = op.audio_kernel(params.as_ref(), &refs, &mut kcx) else {
                panic!(
                    "{} {}：音声を出すのにカーネルがありません",
                    op.id(),
                    ex.name
                );
            };
            let kernel = kernel.unwrap_or_else(|e| panic!("{} {}: {e}", op.id(), ex.name));
            f(
                op.id(),
                ex.name,
                &inputs,
                whole,
                &cx.warnings,
                kernel.as_ref(),
                &kcx.warnings,
            );
            checked += 1;
        }
    }
    checked
}

/// E18 のテスト群のエンジン：今の登録表に、試験の状態を運ぶ操作（`test.iir1`。状態の表を申告して表から区間を描くカーネル。登録しない）を
/// 足したもの（M17 段 1）。今の操作の確認は変わらず、状態を運ぶカーネルも同じテスト群に掛かる。
fn stateful_engine() -> Engine {
    kura_test_support::testing::stateful::engine().unwrap()
}

/// 音声のチャンクの長さ（E18 の区切りに使う）。
const C: usize = kura_engine::value::AUDIO_CHUNK;

/// E18：区間ごとに描いても（チャンク 1・7・4,096・C−1・C・C+1・全体。C は音声のチャンク）値が同じ。音声を出すすべての
/// 操作の例（旧バージョン・退役を含む登録表の全部）で確認する。
#[test]
fn e18_chunked_rendering_matches() {
    let checked = for_each_audio_example(|op, name, _inputs, whole, _, kernel, _| {
        let shape = (kernel.rate(), kernel.channels(), kernel.frames());
        let want_shape = (whole.rate(), whole.channels(), whole.frames() as u64);
        assert_eq!(shape, want_shape, "{op} {name}");
        for chunk in [1usize, 7, 4_096, C - 1, C, C + 1, usize::MAX] {
            for ch in 0..kernel.channels() {
                let len = kernel.frames() as usize;
                let mut got = vec![0f32; len];
                let mut start = 0usize;
                while start < len {
                    let end = start.saturating_add(chunk).min(len);
                    kernel
                        .render(ch, start as u64, &mut got[start..end])
                        .unwrap_or_else(|e| panic!("{op} {name}: {e}"));
                    start = end;
                }
                let want = &whole.to_planes().unwrap()[ch][..];
                assert!(
                    got.iter()
                        .zip(want)
                        .all(|(a, b)| a.to_bits() == b.to_bits()),
                    "{op} {name}：チャンク {chunk}・チャンネル {ch} で値が違う"
                );
            }
            // 組を一度に描く API（M17 段 1）も同じ値
            let w = kernel.lane_width();
            assert!(
                w > 0 && kernel.channels() % w == 0,
                "{op} {name}：組の幅 {w}"
            );
            for lane in 0..kernel.channels() / w {
                let len = kernel.frames() as usize;
                let mut got = vec![vec![0f32; len]; w];
                let mut start = 0usize;
                while start < len {
                    let end = start.saturating_add(chunk).min(len);
                    let mut refs: Vec<&mut [f32]> =
                        got.iter_mut().map(|g| &mut g[start..end]).collect();
                    kernel
                        .render_lane(lane, start as u64, &mut refs)
                        .unwrap_or_else(|e| panic!("{op} {name}: {e}"));
                    start = end;
                }
                for (c, g) in got.iter().enumerate() {
                    let want = &whole.to_planes().unwrap()[lane * w + c][..];
                    assert!(
                        g.iter().zip(want).all(|(a, b)| a.to_bits() == b.to_bits()),
                        "{op} {name}：チャンク {chunk}・組 {lane} のチャンネル {c} で値が違う"
                    );
                }
            }
        }
    });
    assert!(checked > 0);
}

/// E18（M13 段 1）：カーネルの規約のうち値でないもの。カーネルのメタデータ（`meta()`、なければ入力 0 のもの。写像方法は実行器が
/// 再適用する）と、カーネルを作るときの警告は `apply` と同じ。`apply` が拒否する引数は、カーネルを作るときにも同じエラーで拒否する。
#[test]
fn kernel_meta_warnings_and_errors_match_apply() {
    let mut warned = 0;
    let checked = for_each_audio_example(|op, name, inputs, whole, warnings, kernel, kwarnings| {
        let input_meta = match inputs.first() {
            Some(Value::Audio(a)) => a.meta.clone(),
            _ => AudioMeta::default(),
        };
        let meta = kernel.meta().unwrap_or(input_meta);
        assert_eq!(meta, whole.meta, "{op} {name}：メタデータが apply と違う");
        assert_eq!(kwarnings, warnings, "{op} {name}：警告が apply と違う");
        warned += usize::from(!warnings.is_empty());
    });
    assert!(checked > 0);
    // 正規化の GainLimited・LoudnessUnmeasurable の例がテスト群に入っている
    assert!(warned >= 2, "{warned}");

    // apply が拒否する引数
    let short = noise(48_000, 2, 100, 1);
    let cases: Vec<(&str, serde_json::Value, Value)> = vec![
        (
            "audio.trim",
            json!({ "start": 10, "end": 5 }),
            short.clone(),
        ),
        (
            "audio.trim",
            json!({ "start": 0, "end": 101 }),
            short.clone(),
        ),
        (
            "audio.fade",
            json!({ "fadeIn": 101, "fadeOut": 0, "curve": "linear" }),
            short.clone(),
        ),
        (
            "audio.fade",
            json!({ "fadeIn": 0, "fadeOut": 101, "curve": "equalPower" }),
            short.clone(),
        ),
        (
            "audio.set_loop",
            json!({ "loop": { "start": 10, "end": 101 } }),
            short.clone(),
        ),
        // 係数の表が大きすぎる
        (
            "audio.resample",
            json!({ "rate": 191_999 }),
            noise(192_000, 1, 10, 2),
        ),
        // 変換すると 0 フレーム
        (
            "audio.resample",
            json!({ "rate": 8_000 }),
            noise(192_000, 1, 1, 3),
        ),
    ];
    let engine = stateful_engine();
    for (id, params, input) in cases {
        let op = engine
            .registry()
            .all()
            .into_iter()
            .find(|o| o.id() == id && o.version() == 1)
            .unwrap();
        let p = op
            .parse(&params)
            .unwrap_or_else(|e| panic!("{id} {params}: {e:?}"));
        let limits = Limits::default();
        let mut cx = kura_engine::op::ApplyCx::new(&NoMonitor, &limits, 0, kura_engine::doc::RULES);
        let applied = op.apply(p.as_ref(), &[&input], &mut cx);
        let Err(want) = applied else {
            panic!("{id} {params}：apply が拒否しない");
        };
        let mut kcx =
            kura_engine::op::ApplyCx::new(&NoMonitor, &limits, 0, kura_engine::doc::RULES);
        match op.audio_kernel(p.as_ref(), &[&input], &mut kcx) {
            Some(Err(got)) => assert_eq!(got.to_string(), want.to_string(), "{id} {params}"),
            Some(Ok(_)) => panic!("{id} {params}：カーネルが拒否しない（apply は {want}）"),
            None => panic!("{id}：カーネルがない"),
        }
    }
}

/// E18（M13 段 1）：入力 0 を遅延の値（ソースの参照のチャンク。`MemorySource`）にしても、カーネルを区間ごとに描いた値・`apply` の
/// 値・メタデータ・警告は、常駐の入力と同じ。
#[test]
fn e18_lazy_inputs_render_the_same() {
    use kura_engine::audio::source::MemorySource;
    let engine = stateful_engine();
    let mut checked = 0;
    for op in engine.registry().all() {
        for ex in op.examples().unwrap() {
            let inputs: Vec<Value> = ex.inputs.iter().map(|g| g.generate().unwrap()).collect();
            let Some(Value::Audio(first)) = inputs.first() else {
                continue;
            };
            let lazy = Audio::from_source(
                Arc::new(MemorySource::new(first.clone()).unwrap()),
                first.meta.clone(),
            )
            .unwrap();
            let mut lazy_inputs = inputs.clone();
            lazy_inputs[0] = Value::Audio(Arc::new(lazy));
            let params = op.parse(&ex.params).unwrap();
            let limits = Limits::default();
            let run = |ins: &[Value]| {
                let refs: Vec<&Value> = ins.iter().collect();
                let mut cx =
                    kura_engine::op::ApplyCx::new(&NoMonitor, &limits, 0, kura_engine::doc::RULES);
                let v = op.apply(params.as_ref(), &refs, &mut cx).map(|a| a.value);
                (v.map_err(|e| e.to_string()), cx.warnings)
            };
            let (want, want_warn) = run(&inputs);
            let (got, got_warn) = run(&lazy_inputs);
            assert_eq!(got_warn, want_warn, "{} {}", op.id(), ex.name);
            let (Ok(Value::Audio(want)), Ok(Value::Audio(got))) = (&want, &got) else {
                assert_eq!(got.is_ok(), want.is_ok(), "{} {}", op.id(), ex.name);
                continue;
            };
            assert_eq!(got.meta, want.meta, "{} {}", op.id(), ex.name);
            let (g, w) = (got.to_planes().unwrap(), want.to_planes().unwrap());
            assert!(
                g.iter().zip(&w).all(|(a, b)| a
                    .iter()
                    .zip(b.iter())
                    .all(|(x, y)| x.to_bits() == y.to_bits())),
                "{} {}",
                op.id(),
                ex.name
            );
            // カーネルをチャンク C+1 ずつ描いても同じ
            let refs: Vec<&Value> = lazy_inputs.iter().collect();
            let mut kcx =
                kura_engine::op::ApplyCx::new(&NoMonitor, &limits, 0, kura_engine::doc::RULES);
            let kernel = op
                .audio_kernel(params.as_ref(), &refs, &mut kcx)
                .unwrap()
                .unwrap();
            for (ch, w) in w.iter().enumerate() {
                let mut out = vec![0f32; w.len()];
                for (i, part) in out.chunks_mut(C + 1).enumerate() {
                    kernel
                        .render(ch, (i * (C + 1)) as u64, part)
                        .unwrap_or_else(|e| panic!("{} {}: {e}", op.id(), ex.name));
                }
                assert!(
                    out.iter()
                        .zip(w.iter())
                        .all(|(x, y)| x.to_bits() == y.to_bits()),
                    "{} {}：カーネル",
                    op.id(),
                    ex.name
                );
            }
            checked += 1;
        }
    }
    assert!(checked >= 7, "{checked}");
}

/// E18（M13 段 1）：入力 0 を、出力のチャンク 1 つ（とチャンクの境をまたぐ 2 つ）の `audio_reach` の逆写像の外を無効に
/// した部分の値にしても、カーネルがそのチャンクを描いた値は `apply` と同じで、無効なチャンクを読まない。申告した解析（normalize の
/// 計測）は全体の入力で解いたものを先に入れる（実行器と同じ）。全例（旧バージョン・退役を含む）で。
#[test]
fn e18_partial_inputs_render_the_same() {
    use kura_engine::render::audio::{chunk_spans, chunks_covering};
    use kura_engine::render::region::Area;
    let engine = stateful_engine();
    let mut checked = 0;
    for op in engine.registry().all() {
        for ex in op.examples().unwrap() {
            let inputs: Vec<Value> = ex.inputs.iter().map(|g| g.generate().unwrap()).collect();
            let Some(Value::Audio(first)) = inputs.first() else {
                continue;
            };
            let params = op.parse(&ex.params).unwrap();
            let limits = Limits::default();
            let refs: Vec<&Value> = inputs.iter().collect();
            let mut cx =
                kura_engine::op::ApplyCx::new(&NoMonitor, &limits, 0, kura_engine::doc::RULES);
            let Ok(applied) = op.apply(params.as_ref(), &refs, &mut cx) else {
                continue;
            };
            let Value::Audio(whole) = &applied.value else {
                continue;
            };
            let shape = inputs[0].shape();
            let reach = op.audio_reach(params.as_ref(), &[shape]).unwrap();
            let out_shape = applied.value.shape();
            let frames = whole.frames();
            let count = frames.div_ceil(C);
            let mut picks: Vec<Vec<usize>> = (0..count).map(|k| vec![k]).collect();
            if count > 1 {
                picks.push(vec![0, 1]);
            }
            for pick in picks {
                let mut set = kura_engine::value::ChunkSet::empty(count);
                for k in &pick {
                    set.insert(*k);
                }
                let out_area = Area::samples(chunk_spans(&set, frames));
                let in_need = reach.backward_in(&out_area, &out_shape);
                let keep = chunks_covering(&in_need, first.frames());
                let part = Value::Audio(Arc::new(first.keep_only(&keep)));
                let mut kcx =
                    kura_engine::op::ApplyCx::new(&NoMonitor, &limits, 0, kura_engine::doc::RULES);
                for need in op.needs(params.as_ref(), &[shape]).unwrap() {
                    let a = engine.analyses().get(need.id, need.v).unwrap();
                    let acx = kura_engine::analysis::AnalyzeCx {
                        mon: &NoMonitor,
                        limits: &limits,
                    };
                    let out = a.run_any(&need.params, &inputs[0], &acx).unwrap();
                    kcx.preload(&need, &part, out).unwrap();
                }
                let mut part_inputs = inputs.clone();
                part_inputs[0] = part.clone();
                let part_refs: Vec<&Value> = part_inputs.iter().collect();
                let kernel = op
                    .audio_kernel(params.as_ref(), &part_refs, &mut kcx)
                    .unwrap()
                    .unwrap_or_else(|e| panic!("{} {}: {e}", op.id(), ex.name));
                assert_eq!(kcx.warnings, cx.warnings, "{} {}", op.id(), ex.name);
                for k in &pick {
                    let range = whole.chunk_range(*k);
                    for ch in 0..kernel.channels() {
                        let mut got = vec![0f32; range.len()];
                        kernel
                            .render(ch, range.start as u64, &mut got)
                            .unwrap_or_else(|e| panic!("{} {} {k}: {e}", op.id(), ex.name));
                        let want = whole.chunk_data(ch, *k).unwrap();
                        assert!(
                            got.iter()
                                .zip(want.iter())
                                .all(|(a, b)| a.to_bits() == b.to_bits()),
                            "{} {}：チャンク {k}・チャンネル {ch}",
                            op.id(),
                            ex.name
                        );
                    }
                }
                let Value::Audio(p) = &part else { panic!() };
                assert!(
                    !p.holes_read(),
                    "{} {}：無効なチャンクを読んだ",
                    op.id(),
                    ex.name
                );
                checked += 1;
            }
        }
    }
    assert!(checked >= 30, "{checked}");
}

/// E18（M13 段 1）：`passthrough` が Some(off) のカーネルの出力は、入力 0 の同じチャンネルを off ずらしてコピーしたもの（ビット一致）。
/// 実行器はこれを使ってチャンクを入力の実体で共有する。ずらすカーネル（trim）とずらさないカーネル（恒等）がテスト群に入っていること。
#[test]
fn passthrough_is_a_shifted_copy() {
    let (mut shifted, mut same) = (0, 0);
    for_each_audio_example(|op, name, inputs, _whole, _, kernel, _| {
        let Some(off) = kernel.passthrough() else {
            return;
        };
        let Some(Value::Audio(src)) = inputs.first() else {
            panic!("{op} {name}：passthrough なのに入力 0 が音声でない");
        };
        assert_eq!(kernel.channels(), src.channels(), "{op} {name}");
        assert_eq!(kernel.rate(), src.rate(), "{op} {name}");
        let n = kernel.frames() as usize;
        let off = usize::try_from(off).unwrap();
        assert!(
            off + n <= src.frames(),
            "{op} {name}：ずらしたコピーが入力の外"
        );
        for ch in 0..kernel.channels() {
            let mut got = vec![0f32; n];
            kernel.render(ch, 0, &mut got).unwrap();
            let want = &src.to_planes().unwrap()[ch][off..off + n];
            assert!(
                got.iter()
                    .zip(want)
                    .all(|(a, b)| a.to_bits() == b.to_bits()),
                "{op} {name}：チャンネル {ch} がずらしたコピーでない"
            );
        }
        if off == 0 {
            same += 1;
        } else {
            shifted += 1;
        }
    });
    assert!(shifted > 0 && same > 0, "{shifted} {same}");
}

/// EBU Tech 3341 の試験信号：1 kHz の正弦波を、区間ごとの dBFS（ピーク）で、全チャンネルに同相で入れる。
fn ebu_sine(rate: u32, channels: &[f64], segments: &[(f64, f64)]) -> Value {
    let frames: Vec<usize> = segments
        .iter()
        .map(|(secs, _)| (secs * f64::from(rate)).round() as usize)
        .collect();
    let total: usize = frames.iter().sum();
    let mut planes = Vec::new();
    for ch_db in channels {
        let mut p = Vec::with_capacity(total);
        let mut n = 0usize;
        for ((_, db), len) in segments.iter().zip(&frames) {
            let amp = kura_engine::math::db_to_gain(*db + ch_db);
            for _ in 0..*len {
                let t = n as f64 / f64::from(rate);
                p.push(
                    (amp * kura_engine::math::sin(2.0 * std::f64::consts::PI * 1000.0 * t)) as f32,
                );
                n += 1;
            }
        }
        planes.push(Arc::new(p));
    }
    Value::Audio(Arc::new(
        Audio::new(rate, planes, AudioMeta::default()).unwrap(),
    ))
}

/// E19：ラウドネスの計測が EBU Tech 3341 の試験信号で ±0.1 LU。正規化したあとの積分ラウドネスが目標の ±0.1 LU。
#[test]
fn e19_loudness_matches_ebu_3341() {
    let stereo = [0.0, 0.0];
    let cases: Vec<(&str, Value, f64)> = vec![
        ("1", ebu_sine(48_000, &stereo, &[(20.0, -23.0)]), -23.0),
        ("2", ebu_sine(48_000, &stereo, &[(20.0, -33.0)]), -33.0),
        (
            "3",
            ebu_sine(
                48_000,
                &stereo,
                &[(10.0, -36.0), (60.0, -23.0), (10.0, -36.0)],
            ),
            -23.0,
        ),
        (
            "4",
            ebu_sine(
                48_000,
                &stereo,
                &[
                    (10.0, -72.0),
                    (10.0, -36.0),
                    (60.0, -23.0),
                    (10.0, -36.0),
                    (10.0, -72.0),
                ],
            ),
            -23.0,
        ),
        (
            "5",
            ebu_sine(
                48_000,
                &stereo,
                &[(20.0, -26.0), (20.1, -20.0), (20.0, -26.0)],
            ),
            -23.0,
        ),
        // 5.0：L・R は −28、C は −24、Ls・Rs は −30 dBFS
        (
            "6",
            ebu_sine(48_000, &[-5.0, -5.0, -1.0, -7.0, -7.0], &[(20.0, -23.0)]),
            -23.0,
        ),
        (
            "1 at 44.1k",
            ebu_sine(44_100, &stereo, &[(20.0, -23.0)]),
            -23.0,
        ),
    ];
    for (name, v, want) in &cases {
        let m = loudness::measure(audio(v), &NoMonitor).unwrap();
        assert!(
            (m.integrated - want).abs() <= 0.1,
            "試験 {name}：{} LUFS（期待 {want}）",
            m.integrated
        );
    }
    // 正規化：目標 -23 と -16 に合わせる。利得をかけると絶対ゲート（−70 LKFS）をまたぐブロックが入れ替わる入力
    // （検証で見つけた形。1 回の計測の差では 1.6〜3.3 LU ずれ、静かな入力は計測できないとされた）も含める
    let mut cases = cases;
    for (name, segments) in [
        ("gate-10s-69-60s-71", vec![(10.0, -69.0), (60.0, -71.0)]),
        ("gate-20s-64-40s-71", vec![(20.0, -64.0), (40.0, -71.0)]),
        // 全体が −70 LKFS より静かな入力（利得をかければゲートを通る）
        ("gate-quiet-only", vec![(10.0, -75.0), (10.0, -82.0)]),
    ] {
        cases.push((name, ebu_sine(8_000, &stereo, &segments), f64::NAN));
    }
    for target in [-23.0, -16.0] {
        for (name, v, _) in &cases {
            let out = op(
                "audio.normalize",
                json!({ "target": target, "peakLimit": null }),
                v.clone(),
            );
            let m = loudness::measure(audio(&out), &NoMonitor).unwrap();
            assert!(
                (m.integrated - target).abs() <= 0.1,
                "試験 {name} を {target} に正規化：{} LUFS",
                m.integrated
            );
        }
    }
}

/// EBU Tech 3341 の 15〜19：トゥルーピークが +0.2/−0.4 dB に入る。
#[test]
fn e19_true_peak_matches_ebu_3341() {
    let rate = 48_000u32;
    let make = |div: f64, amp: f64, phase_deg: f64| {
        let frames = rate as usize;
        let fade = (0.01 * f64::from(rate)) as usize;
        let p: Vec<f32> = (0..frames)
            .map(|n| {
                let env = if n < fade {
                    n as f64 / fade as f64
                } else if n >= frames - fade {
                    (frames - 1 - n) as f64 / fade as f64
                } else {
                    1.0
                };
                let ph = phase_deg.to_radians();
                (env * amp
                    * kura_engine::math::sin(2.0 * std::f64::consts::PI * n as f64 / div + ph))
                    as f32
            })
            .collect();
        let planes = vec![Arc::new(p.clone()), Arc::new(p)];
        Audio::new(rate, planes, AudioMeta::default()).unwrap()
    };
    let cases = [
        ("15", make(4.0, 0.5, 0.0), -6.0),
        ("16", make(4.0, 0.5, 45.0), -6.0),
        ("17", make(6.0, 0.5, 60.0), -6.0),
        ("18", make(8.0, 0.5, 67.5), -6.0),
        ("19", make(4.0, 1.41, 45.0), 3.0),
    ];
    for (name, a, want) in &cases {
        let m = loudness::measure(a, &NoMonitor).unwrap();
        assert!(
            m.true_peak_db <= want + 0.2 && m.true_peak_db >= want - 0.4,
            "試験 {name}：{} dBTP（期待 {want}）",
            m.true_peak_db
        );
    }
}

/// 音声の書き出しの設定（可逆の形式は 24 ビット、Ogg Vorbis は既定の品質）。
fn audio_opts(format: &str) -> serde_json::Value {
    if format == "ogg" {
        json!({})
    } else {
        json!({ "bits": 24 })
    }
}

/// Ogg のページのシリアル番号と CRC を 0 にしたもの（シリアル番号は値のダイジェストから決まるので、メタデータが変わると
/// 変わる。それ以外のバイト列を比べる）。
fn without_serial(ogg: &[u8]) -> Vec<u8> {
    let mut b = ogg.to_vec();
    let mut at = 0usize;
    while at < b.len() {
        assert_eq!(&b[at..at + 4], b"OggS", "ページのマジックナンバー（{at}）");
        let n = usize::from(b[at + 26]);
        let body: usize = b[at + 27..at + 27 + n]
            .iter()
            .map(|l| usize::from(*l))
            .sum();
        b[at + 14..at + 18].fill(0);
        b[at + 22..at + 26].fill(0);
        at += 27 + n + body;
    }
    b
}

/// 値のサンプルはそのままに、メタデータだけを `meta` に替える。
fn with_meta_of(v: &Value, meta: &AudioMeta) -> Value {
    let mut a = (**audio(v)).clone();
    a.meta = meta.clone();
    Value::Audio(Arc::new(a))
}

/// E20：WAV の smpl・cue、AIFF の MARK・INST、FLAC・Ogg Vorbis の LOOPSTART・LOOPLENGTH を読んで書いても保たれる
/// （マーカーを持たないのは FLAC と Ogg Vorbis）。
#[test]
fn e20_loop_points_round_trip() {
    let input = noise_with_meta(30_000);
    for format in ["wav", "aiff", "flac", "ogg"] {
        let bytes = encode(&input, format, audio_opts(format));
        let back = decode(&bytes, format);
        let (src, got) = (&audio(&input).meta, &audio(&back).meta);
        assert_eq!(got.loop_range, src.loop_range, "{format} のループ点");
        if !matches!(format, "flac" | "ogg") {
            assert_eq!(got.markers, src.markers, "{format} のマーカー");
        }
        if format == "ogg" {
            // 非可逆なのでサンプルは変わる：読んだメタデータを元のサンプルに付けて書くと、シリアル番号（値のダイジェストから
            // 決まる）のほかは同じバイト列。読んだ値を書き直して読んでもループ点は同じ
            let again = encode(&with_meta_of(&input, got), format, audio_opts(format));
            assert_eq!(
                without_serial(&bytes),
                without_serial(&again),
                "{format} の書き直し（メタデータ）"
            );
            let twice = decode(&encode(&back, format, audio_opts(format)), format);
            assert_eq!(audio(&twice).meta.loop_range, src.loop_range, "{format}");
            assert_eq!(audio(&twice).frames(), audio(&input).frames(), "{format}");
        } else {
            // 書き直しても同じ
            let again = encode(&back, format, audio_opts(format));
            assert_eq!(bytes, again, "{format} の書き直し");
        }
    }
    // ループの端：先頭から、終わりまで、1 フレームだけ
    for (start, end) in [
        (0u64, 30_000u64),
        (0, 1),
        (29_999, 30_000),
        (12_345, 12_346),
    ] {
        let mut a = (**audio(&noise(48_000, 1, 30_000, 9))).clone();
        a.meta.loop_range = Some(LoopRange { start, end });
        a.meta.markers = vec![Marker {
            pos: 0,
            name: "zero".into(),
        }];
        let v = Value::Audio(Arc::new(a));
        for format in ["wav", "aiff", "flac", "ogg"] {
            let back = decode(&encode(&v, format, audio_opts(format)), format);
            assert_eq!(
                audio(&back).meta.loop_range,
                Some(LoopRange { start, end }),
                "{format} {start}..{end}"
            );
        }
    }
}

/// E20：他のツール（vorbis_rs）で書いた Ogg Vorbis の LOOPSTART・LOOPLENGTH を読む。
#[test]
fn e20_ogg_loop_comments_are_read() {
    let path = kura_engine_tests::engine_root()
        .join("fixtures")
        .join("ogg-vorbis-loop.ogg");
    let bytes = std::fs::read(path).unwrap();
    let v = decode(&bytes, "ogg");
    assert_eq!(
        audio(&v).meta.loop_range,
        Some(LoopRange {
            start: 4_410,
            end: 4_410 + 22_050
        })
    );
}

/// E20：範囲の外・長さ 0・逆向きのループ点は、どの形式も書かない（WAV・AIFF はループのチャンクを、FLAC・Ogg Vorbis は
/// LOOPSTART・LOOPLENGTH を。`start < end ≤ 長さ` だけを書く）。書き出しは落ちず（逆向きでも引き算があふれない）、
/// ループ点のない入力と同じバイト列になる（Ogg Vorbis はシリアル番号と CRC を除く。シリアル番号は値のダイジェストから決まる）。
#[test]
fn e20_invalid_loop_points_are_not_written() {
    let frames = 12_000u64;
    let base = noise(44_100, 2, frames, 9);
    let plain: Vec<(&str, Vec<u8>)> = ["wav", "aiff", "flac", "ogg"]
        .into_iter()
        .map(|f| (f, encode(&base, f, audio_opts(f))))
        .collect();
    for (start, end) in [
        // 始まりが長さ以上・終わりが長さを超える
        (frames, frames + 5),
        (100, frames + 100),
        (0, frames + 1),
        (0, u64::MAX),
        // 長さ 0
        (5, 5),
        (0, 0),
        (frames, frames),
        // 逆向き
        (10, 5),
        (frames, 0),
        (u64::MAX, 0),
    ] {
        let mut a = (**audio(&base)).clone();
        a.meta.loop_range = Some(LoopRange { start, end });
        let v = Value::Audio(Arc::new(a));
        for (format, want) in &plain {
            let bytes = CodecSet::pinned()
                .encode_bytes(&v, format, &audio_opts(format), &NoMonitor)
                .unwrap_or_else(|e| panic!("{format} {start}..{end}: {e}"))
                .0;
            assert!(
                !bytes.windows(9).any(|w| w == b"LOOPSTART")
                    && !bytes.windows(10).any(|w| w == b"LOOPLENGTH"),
                "{format} {start}..{end}：LOOPSTART・LOOPLENGTH を書いた"
            );
            if *format == "ogg" {
                assert_eq!(
                    without_serial(&bytes),
                    without_serial(want),
                    "{format} {start}..{end}"
                );
            } else {
                assert_eq!(&bytes, want, "{format} {start}..{end}");
            }
            assert_eq!(
                audio(&decode(&bytes, format)).meta.loop_range,
                None,
                "{format} {start}..{end}"
            );
        }
    }
}

/// タグの別名（既知の名前と同じ名前の `vorbis:KEY`、大文字と小文字だけが違う `vorbis:KEY`、COMMENT と DESCRIPTION、
/// COPYRIGHT と小文字ちょうどの `cprt`）は、FLAC・Ogg Vorbis に先の 1 つだけを書く（既知の名前を優先。読み取りは同じ名前の
/// 2 つめ以降を捨てる）。読み取りが別の名前にする `CPRT`（`vorbis:CPRT` と読む）は消さない。書いて読んだメタデータを
/// 書き直すと同じバイト列（Ogg Vorbis は元のサンプルに付けて、シリアル番号と CRC を除いて比べる）。
#[test]
fn duplicate_tag_names_are_written_once() {
    for (tags, want) in [
        (
            vec![("artist", "A"), ("vorbis:ARTIST", "B")],
            vec![("artist", "A")],
        ),
        (
            vec![("vorbis:foo", "x"), ("vorbis:FOO", "y")],
            vec![("vorbis:FOO", "y")],
        ),
        (
            vec![
                ("comment", "c"),
                ("vorbis:DESCRIPTION", "d"),
                ("vorbis:description", "e"),
            ],
            vec![("comment", "c")],
        ),
        (
            vec![
                ("title", "T"),
                ("vorbis:title", "t"),
                ("vorbis:BAR", "b"),
                ("vorbis:bar", "c"),
                ("vorbis:Bar", "d"),
            ],
            vec![("title", "T"), ("vorbis:BAR", "b")],
        ),
        (
            vec![("copyright", "X"), ("vorbis:cprt", "Y")],
            vec![("copyright", "X")],
        ),
        (
            vec![
                ("copyright", "X"),
                ("vorbis:CPRT", "Z"),
                ("vorbis:cprt", "Y"),
            ],
            vec![("copyright", "X"), ("vorbis:CPRT", "Z")],
        ),
    ] {
        let mut a = (**audio(&noise(8_000, 1, 2_000, 3))).clone();
        for (k, val) in &tags {
            a.meta.tags.insert((*k).into(), (*val).into());
        }
        let v = Value::Audio(Arc::new(a));
        for format in ["flac", "ogg"] {
            let opts = if format == "ogg" {
                json!({})
            } else {
                json!({ "bits": 16 })
            };
            let bytes = encode(&v, format, opts.clone());
            let back = decode(&bytes, format);
            let mut got: Vec<(String, String)> = audio(&back)
                .meta
                .tags
                .iter()
                .filter(|(k, _)| k.as_str() != "vorbis:ENCODER")
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            got.sort();
            let want: Vec<(String, String)> = want
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect();
            assert_eq!(got, want, "{format} {tags:?}");
            let again = encode(&with_meta_of(&v, &audio(&back).meta), format, opts);
            if format == "ogg" {
                assert_eq!(without_serial(&again), without_serial(&bytes), "{tags:?}");
            } else {
                assert_eq!(again, bytes, "{format} {tags:?}");
            }
        }
    }
}

/// 読み取りの上限（4,096 バイト）より長いタグは、AIFF・FLAC・Ogg Vorbis の書き出しが文字の境目で切り詰める。書いて読み直した
/// 値を書き直すと同じバイト列になる（検証で見つけた：切り詰めずに書くと、自分の読み取りがタグを丸ごと捨てていた）。
/// Ogg Vorbis は非可逆なので、読み直したメタデータを元のサンプルに付けて書き直し、シリアル番号のほかを比べる。
#[test]
fn long_tags_are_clipped_when_written() {
    let mut a = (**audio(&noise(8_000, 1, 300, 5))).clone();
    // 3 バイトの文字を並べて、4,096 バイトの境目が文字の途中に来るようにする
    let long = "あ".repeat(1_400);
    a.meta.tags.insert("title".into(), long.clone());
    a.meta.tags.insert("artist".into(), "a".into());
    // 切り詰めると空白で終わる値（AIFF の読み取りは前後の空白を取るので、書くときにもそろえる。検証で見つけた）
    a.meta.tags.insert("comment".into(), "é ".repeat(2_048));
    let v = Value::Audio(Arc::new(a));
    for format in ["aiff", "flac", "ogg"] {
        let opts = if format == "ogg" {
            json!({})
        } else {
            json!({ "bits": 16 })
        };
        let bytes = encode(&v, format, opts.clone());
        let back = decode(&bytes, format);
        let title = audio(&back).meta.tags.get("title").cloned().unwrap();
        assert_eq!(title, "あ".repeat(4_096 / 3), "{format}");
        assert_eq!(
            audio(&back).meta.tags.get("artist").map(String::as_str),
            Some("a")
        );
        let comment = audio(&back).meta.tags.get("comment").cloned().unwrap();
        assert!(
            comment.len() <= 4_096 && comment.starts_with("é é"),
            "{format}"
        );
        if format == "ogg" {
            let again = encode(&with_meta_of(&v, &audio(&back).meta), format, opts);
            assert_eq!(without_serial(&again), without_serial(&bytes), "{format}");
        } else {
            assert_eq!(encode(&back, format, opts), bytes, "{format}");
        }
    }
}

/// 空の音声は FLAC に書かない（総フレーム数 0 は「不明」の意味で、読み直せない）。WAV・AIFF・Ogg Vorbis は書いて読める
/// （Ogg Vorbis は libvorbis と同じく短いブロックの音声パケット 1 つで、最後のグラニュールが 0）。
#[test]
fn empty_audio_is_refused_by_flac() {
    let empty = Value::Audio(Arc::new(
        Audio::new(8_000, vec![Arc::new(Vec::new())], AudioMeta::default()).unwrap(),
    ));
    let r = CodecSet::pinned().encode_bytes(&empty, "flac", &json!({}), &NoMonitor);
    assert!(
        matches!(r, Err(kura_engine::EngineError::Unsupported(_))),
        "{r:?}"
    );
    for format in ["wav", "aiff", "ogg"] {
        let opts = if format == "ogg" {
            json!({})
        } else {
            json!({ "bits": 16 })
        };
        let back = decode(&encode(&empty, format, opts), format);
        assert_eq!(audio(&back).frames(), 0, "{format}");
        assert_eq!(
            (audio(&back).rate(), audio(&back).channels()),
            (8_000, 1),
            "{format}"
        );
    }
}

/// 正規化は、区間ごとに大きさの違う入力（絶対ゲートをまたぐ区間や、全体が −70 LKFS より静かな入力を含む）でも、
/// 目標（−69〜0 LUFS）の ±0.1 LU に届く（ChaCha8 で作った入力）。
#[test]
fn normalize_reaches_any_target() {
    use rand_chacha::rand_core::Rng;
    let mut r = kura_engine::determinism::rng(0x4E);
    let mut checked = 0;
    for case in 0..100 {
        let n = 2 + r.next_u32() as usize % 3;
        let segments: Vec<(f64, f64)> = (0..n)
            .map(|_| {
                let secs = 0.5 + f64::from(r.next_u32() % 80) / 10.0;
                let db = -100.0 + f64::from(r.next_u32() % 95);
                (secs, db)
            })
            .collect();
        let v = ebu_sine(8_000, &[0.0], &segments);
        let target = -69.0 + f64::from(r.next_u32() % 70);
        let out = op(
            "audio.normalize",
            json!({ "target": target, "peakLimit": null }),
            v.clone(),
        );
        let m = loudness::measure(audio(&out), &NoMonitor).unwrap();
        assert!(
            (m.integrated - target).abs() <= 0.1,
            "{case}: {segments:?} を {target} に：{} LUFS",
            m.integrated
        );
        checked += 1;
    }
    assert_eq!(checked, 100);
}
