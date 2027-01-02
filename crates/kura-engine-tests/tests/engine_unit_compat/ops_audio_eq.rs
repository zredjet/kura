//! `ops/audio/eq.rs` の参照実装照合テスト（ADR-297）。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use kura_engine::error::IssueCode;
use kura_engine::monitor::NoMonitor;
use kura_engine::op::{Op, OpParams};
use kura_engine::ops::audio::eq::{
    Band, BandType, DYN_DEFAULT, Eq, EqParams, Phase, band, moving, resolve,
};
use kura_engine::value::Value;
use serde_json::json;

fn params(bands: Vec<Band>, gain_db: f64) -> EqParams {
    EqParams {
        bands,
        phase: Phase::Minimum,
        gain_db,
    }
}
fn examples() -> Vec<kura_engine::op::Example<EqParams>> {
    Eq::examples()
}

fn eq_json(bands: serde_json::Value) -> serde_json::Value {
    json!({ "bands": bands, "phase": "minimum", "gainDb": 0.0 })
}
/// 素朴な参照：バンドごと・チャンネルごとに、1 サンプルずつ DF-I を回す（M/S は毎サンプルで変換し直す形でなく、カーネルと同じ
/// 「領域が替わる箇所だけ」の規則を素直に書いたもの）。
fn reference(p: &EqParams, planes: &[Vec<f32>], rate: u32) -> Vec<Vec<f32>> {
    kura_test_support::testing::eq::reference(p, planes, rate).unwrap()
}
/// 最小位相のすべての例で、操作の値（表を解いてカーネルで描いたもの）が素朴な参照とビット一致し、警告が推論の扱いのとおり。
#[test]
fn examples_match_the_reference() {
    let engine = kura_engine::Engine::new().unwrap();
    for ex in examples()
        .into_iter()
        .filter(|ex| ex.params.phase == Phase::Minimum)
    {
        let input = ex.inputs[0].generate().unwrap();
        let Value::Audio(a) = &input else { panic!() };
        let planes: Vec<Vec<f32>> = (0..a.channels())
            .map(|c| {
                let mut p = vec![0f32; a.frames()];
                a.read(c, 0, &mut p).unwrap();
                p
            })
            .collect();
        let graph = kura_test_support::testing::single_node_graph(
            Eq::ID,
            Eq::VERSION,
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
        let want = reference(&ex.params, &planes, a.rate());
        for (c, w) in want.iter().enumerate() {
            let mut g = vec![0f32; got.frames()];
            got.read(c, 0, &mut g).unwrap();
            assert!(
                g.iter().zip(w).all(|(x, y)| x.to_bits() == y.to_bits()),
                "{}：チャンネル {c}",
                ex.name
            );
        }
        let codes: Vec<IssueCode> = r.warnings.iter().map(|w| w.code).collect();
        let want_codes: &[IssueCode] = match ex.name {
            "mono-drops-side" | "three-channels" | "dynamic-mono-drops-side" => {
                &[IssueCode::BandDropped]
            }
            "near-and-above-nyquist" => &[
                IssueCode::FrequencyClamped,
                IssueCode::FrequencyClamped,
                IssueCode::BandDropped,
                IssueCode::BandDropped,
            ],
            "non-finite-samples" | "dynamic-non-finite" => &[IssueCode::NonFiniteSamples],
            _ => &[],
        };
        assert_eq!(codes, want_codes, "{}", ex.name);
    }
}
/// 動くバンドの例は本当に動く（動きを外した値と違う）。幅 0 の動きは動きのないバンドとビット単位で同じ。直線位相との組は
/// 拒否する。動きはベル・シェルフだけに書け、範囲を確認する。
#[test]
fn dynamic_bands_move_and_are_checked() {
    let strip = |p: &EqParams| EqParams {
        bands: p
            .bands
            .iter()
            .map(|b| Band {
                dynamic: None,
                ..b.clone()
            })
            .collect(),
        ..p.clone()
    };
    for ex in examples()
        .into_iter()
        .filter(|ex| ex.params.bands.iter().any(|b| b.dynamic.is_some()))
    {
        let input = ex.inputs[0].generate().unwrap();
        let Value::Audio(a) = &input else { panic!() };
        let planes: Vec<Vec<f32>> = (0..a.channels())
            .map(|c| {
                let mut p = vec![0f32; a.frames()];
                a.read(c, 0, &mut p).unwrap();
                p
            })
            .collect();
        let moved = reference(&ex.params, &planes, a.rate());
        let still = reference(&strip(&ex.params), &planes, a.rate());
        let same = moved
            .iter()
            .flatten()
            .zip(still.iter().flatten())
            .all(|(x, y)| x.to_bits() == y.to_bits());
        assert_eq!(same, ex.name == "dynamic-range-zero", "{}", ex.name);
    }
    // 直線位相と動くバンドは拒否する（幅 0 は動きなしなので通す）
    let mut lin = params(
        vec![moving(
            band(BandType::Bell, 1_000.0, 0.0, 1.0),
            -24.0,
            -6.0,
            10.0,
            150.0,
            4.0,
        )],
        0.0,
    );
    lin.phase = Phase::Linear;
    let e = resolve(&lin, 48_000, 2).unwrap_err();
    assert_eq!(e.0[0].code, IssueCode::BadParams);
    lin.bands[0].dynamic.as_mut().unwrap().range_db = 0.0;
    assert!(resolve(&lin, 48_000, 2).is_ok());
    // 範囲：ベル・シェルフだけ・各項目の上下限・未知の項目
    let schema = EqParams::schema();
    let bad = |b: serde_json::Value| !schema.check_ranges(&eq_json(b)).is_empty();
    let dynamic =
        |kind: &str, d: serde_json::Value| json!([{ "type": kind, "freq": 1000.0, "dynamic": d }]);
    for kind in ["bell", "lowShelf", "highShelf"] {
        assert!(!bad(dynamic(kind, json!({}))), "{kind}");
    }
    for kind in ["lowCut", "highCut", "notch", "bandPass", "tilt"] {
        assert!(bad(dynamic(kind, json!({}))), "{kind}");
    }
    for (key, lo, hi) in [
        ("thresholdDb", -60.5, 0.5),
        ("rangeDb", -30.5, 30.5),
        ("attackMs", 0.05, 250.5),
        ("releaseMs", 9.5, 2_500.5),
        ("ratio", 0.5, 100.5),
    ] {
        assert!(bad(dynamic("bell", json!({ key: lo }))), "{key}");
        assert!(bad(dynamic("bell", json!({ key: hi }))), "{key}");
    }
    let parsed: Result<EqParams, _> =
        serde_json::from_value(eq_json(dynamic("bell", json!({ "knee": 6.0 }))));
    assert!(parsed.is_err());
    // 書かない項目は既定値、動きのないバンドは `dynamic` を書かない（v1 と同じ正規の形）
    let p: EqParams = serde_json::from_value(eq_json(dynamic("bell", json!({})))).unwrap();
    assert_eq!(p.bands[0].dynamic, Some(DYN_DEFAULT));
    let p: EqParams =
        serde_json::from_value(eq_json(json!([{ "type": "bell", "freq": 1000.0 }]))).unwrap();
    assert!(
        serde_json::to_value(&p).unwrap()["bands"][0]
            .get("dynamic")
            .is_none()
    );
}
/// 正弦の掃引：定常の正弦の出力の振幅が、係数から求めたデジタルの応答と ±0.05 dB（各型・端の周波数）。
#[test]
fn sine_sweep_matches_the_digital_response() {
    use BandType::*;
    let rate = 48_000u32;
    let cases = vec![
        band(Bell, 1_000.0, 9.0, 1.5),
        band(Bell, 18_000.0, -12.0, 3.0),
        band(LowShelf, 300.0, 6.0, 2.0),
        band(HighShelf, 8_000.0, -9.0, 0.5),
        Band {
            slope: 36,
            ..band(LowCut, 200.0, 0.0, 0.7)
        },
        Band {
            slope: 18,
            ..band(HighCut, 5_000.0, 0.0, 0.7)
        },
        band(Notch, 2_000.0, 0.0, 2.0),
        band(BandPass, 700.0, 0.0, 1.0),
        band(Tilt, 1_000.0, 6.0, 0.7),
    ];
    for b in cases {
        let p = params(vec![b.clone()], 0.0);
        let r = resolve(&p, rate, 1).unwrap();
        for f in [60.0, 440.0, 1_000.0, 3_000.0, 9_000.0, 15_000.0] {
            let n = 48_000usize;
            let x: Vec<f32> = (0..n)
                .map(|i| {
                    (0.25
                        * kura_engine::math::sin(
                            2.0 * std::f64::consts::PI * f * i as f64 / f64::from(rate),
                        )) as f32
                })
                .collect();
            let y = &reference(&p, std::slice::from_ref(&x), rate)[0];
            // 後ろ半分の RMS の比（定常）
            let rms = |v: &[f32]| {
                (v[n / 2..]
                    .iter()
                    .map(|s| f64::from(*s) * f64::from(*s))
                    .sum::<f64>()
                    / (n / 2) as f64)
                    .sqrt()
            };
            let got = 20.0 * kura_engine::math::log10(rms(y) / rms(&x));
            let w = 2.0 * std::f64::consts::PI * f / f64::from(rate);
            let want: f64 = r.bands[0].sections.iter().map(|s| s.db(w)).sum();
            if want < -60.0 {
                continue;
            }
            assert!((got - want).abs() < 0.05, "{b:?} {f} Hz：{got} と {want}");
        }
    }
}
