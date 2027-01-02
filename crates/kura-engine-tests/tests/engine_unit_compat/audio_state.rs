//! `audio/state.rs` の参照実装・壊れた表照合テスト（ADR-297）。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use kura_engine::analysis::{AnalysisOutput, AnalyzeCx};
use kura_engine::audio::AudioKernel;
use kura_engine::audio::state::*;
use kura_engine::error::EngineError;
use kura_engine::monitor::NoMonitor;
use kura_engine::shape::Dim;
use kura_engine::value::{AUDIO_CHUNK, Audio, Value};
use kura_test_support::testing::stateful::{Iir1, Iir1Params, reference};
use rand_chacha::rand_core::Rng;
use std::sync::Arc;

fn noise(rate: u32, channels: u16, frames: u64, seed: u64) -> Arc<Audio> {
    match (kura_engine::testgen::InputGen::AudioNoise {
        rate,
        channels,
        frames,
        seed,
    })
    .generate()
    .unwrap()
    {
        Value::Audio(a) => a,
        _ => panic!("音声ではありません"),
    }
}
fn params(lookahead: u64, link: bool, grid: u64) -> Iir1Params {
    Iir1Params {
        b0: 0.4,
        b1: -0.1,
        a1: -0.8,
        lookahead,
        link,
        grid,
        wet: 0.9,
        gain_db: 1.5,
    }
}
fn table(p: &Iir1Params, a: &Arc<Audio>) -> Arc<StateTable> {
    let limits = kura_engine::Limits::default();
    let cx = AnalyzeCx {
        mon: &NoMonitor,
        limits: &limits,
    };
    let m = Arc::new(Iir1::new(a.channels(), &p.state(), 1.0, 1.0));
    Arc::new(TableBuilder::solve(m, p.grid, &Value::Audio(a.clone()), &cx).unwrap())
}
fn kernel(p: &Iir1Params, a: &Arc<Audio>, t: Arc<StateTable>) -> StatefulKernel {
    let m = Iir1::new(
        a.channels(),
        &p.state(),
        p.wet,
        kura_engine::math::db_to_gain(p.gain_db),
    );
    StatefulKernel::new(Arc::new(m), p.grid, t, a.clone()).unwrap()
}
/// 区間を `spans` の順に描いて、全体の平面にする（チャンネルごとに `render` で）。
fn draw(k: &dyn AudioKernel, spans: &[(u64, u64)]) -> Vec<Vec<f32>> {
    let n = k.frames() as usize;
    let mut out = vec![vec![f32::NAN; n]; k.channels()];
    for &(a, b) in spans {
        for (ch, plane) in out.iter_mut().enumerate() {
            k.render(ch, a, &mut plane[a as usize..b as usize]).unwrap();
        }
    }
    out
}
fn bits(p: &[Vec<f32>]) -> Vec<Vec<u32>> {
    p.iter()
        .map(|c| c.iter().map(|x| x.to_bits()).collect())
        .collect()
}
/// 区間を切り方・順によらずに描いても、先頭から順に流した参照とビット一致（格子に 1・5・3·4,096・C・2C、先読み、リンク、
/// 1〜3 チャンネル）。順不同の区間はキャッシュが使えず、表から流し直す経路を通る。
#[test]
fn regions_in_any_order_match_the_reference() {
    let c = AUDIO_CHUNK as u64;
    let mut r = kura_engine::determinism::rng_at(31, 0, 0);
    let mut below = |n: u64| r.next_u64() % n.max(1);
    for (grid, lookahead, link, channels, frames) in [
        (1, 0, false, 1, 900),
        (5, 3, true, 2, 4_000),
        (3 * 4_096, 37, false, 2, 30_000),
        (c, 0, true, 3, c + 500),
        (2 * c, 300, false, 1, 2 * c + 77),
        (4_096, 5_000, true, 2, 3_000),
    ] {
        let a = noise(8_000, channels, frames, grid ^ lookahead);
        let p = params(lookahead, link, grid);
        let want = bits(&reference(&p, &a).unwrap());
        let k = kernel(&p, &a, table(&p, &a));
        // 全体を 1 度に、と順に切った区間
        assert_eq!(bits(&draw(&k, &[(0, frames)])), want, "全体 {grid}");
        let mut cuts = vec![0u64];
        while *cuts.last().unwrap() < frames {
            let at = *cuts.last().unwrap();
            cuts.push((at + 1 + below(frames / 5 + 1)).min(frames));
        }
        let spans: Vec<(u64, u64)> = cuts.windows(2).map(|w| (w[0], w[1])).collect();
        assert_eq!(bits(&draw(&k, &spans)), want, "順 {grid}");
        // 順不同（逆順と乱数の順）
        let mut rev = spans.clone();
        rev.reverse();
        assert_eq!(bits(&draw(&k, &rev)), want, "逆順 {grid}");
        let mut shuffled = spans.clone();
        for i in (1..shuffled.len()).rev() {
            let j = below(i as u64 + 1) as usize;
            shuffled.swap(i, j);
        }
        assert_eq!(bits(&draw(&k, &shuffled)), want, "乱数の順 {grid}");
        // 組を一度に描く API も同じ
        let w = k.lane_width();
        for lane in 0..k.channels() / w {
            let mut got = vec![vec![0f32; frames as usize]; w];
            for &(s, e) in &shuffled {
                let mut refs: Vec<&mut [f32]> = got
                    .iter_mut()
                    .map(|g| &mut g[s as usize..e as usize])
                    .collect();
                k.render_lane(lane, s, &mut refs).unwrap();
            }
            assert_eq!(
                bits(&got),
                want[lane * w..(lane + 1) * w].to_vec(),
                "組 {lane}"
            );
        }
    }
}
/// カーネルの値は「表と入力」だけの関数：ダミーの表（状態をずらしたもの）でも、描き方・順・キャッシュの有無によらず同じ値（E26 のダミーの値で
/// カーネルの経路と apply の経路を照合できる）。
#[test]
fn the_kernel_is_a_function_of_the_table() {
    let a = noise(8_000, 2, 30_001, 9);
    let p = params(11, false, 4_096);
    let fake = Arc::new(table(&p, &a).perturbed(|x| x + 0.25, false));
    let k = kernel(&p, &a, fake.clone());
    let whole = bits(&draw(&k, &[(0, 30_001)]));
    let k = kernel(&p, &a, fake.clone());
    let ones: Vec<(u64, u64)> = (0..30_001u64)
        .step_by(7)
        .map(|s| (s, (s + 7).min(30_001)))
        .collect();
    assert_eq!(bits(&draw(&k, &ones)), whole);
    let k = kernel(&p, &a, fake);
    let mut back = ones.clone();
    back.reverse();
    assert_eq!(bits(&draw(&k, &back)), whole);
    // ダミーの表は参照と違う値になる（表を使っている）
    assert_ne!(whole, bits(&reference(&p, &a).unwrap()));
}
/// 有限でない入力は 0 として処理し、出力のその位置は元のビット列のまま。表はフラグを持つ。
#[test]
fn non_finite_inputs_are_fed_as_zero_and_passed_through() {
    let a = noise(8_000, 2, 9_000, 4);
    let mut planes: Vec<Vec<f32>> = (0..2)
        .map(|ch| {
            let mut p = vec![0f32; 9_000];
            a.read(ch, 0, &mut p).unwrap();
            p
        })
        .collect();
    let payload = f32::from_bits(0x7FC0_1234);
    planes[0][17] = payload;
    planes[1][4_096] = f32::INFINITY;
    let zeroed: Vec<Vec<f32>> = planes
        .iter()
        .map(|p| {
            p.iter()
                .map(|x| if x.is_finite() { *x } else { 0.0 })
                .collect()
        })
        .collect();
    let with = Arc::new(
        Audio::new(
            8_000,
            planes.into_iter().map(Arc::new).collect(),
            Default::default(),
        )
        .unwrap(),
    );
    let without = Arc::new(
        Audio::new(
            8_000,
            zeroed.into_iter().map(Arc::new).collect(),
            Default::default(),
        )
        .unwrap(),
    );
    let p = params(2, true, 1_000);
    let t = table(&p, &with);
    assert!(t.non_finite() && !table(&p, &without).non_finite());
    let got = draw(&kernel(&p, &with, t), &[(0, 9_000)]);
    let clean = draw(&kernel(&p, &without, table(&p, &without)), &[(0, 9_000)]);
    for ch in 0..2 {
        for i in 0..9_000 {
            let want = match (ch, i) {
                (0, 17) => payload.to_bits(),
                (1, 4_096) => f32::INFINITY.to_bits(),
                _ => clean[ch][i].to_bits(),
            };
            assert_eq!(got[ch][i].to_bits(), want, "{ch} {i}");
        }
    }
}
/// 正規の形のリーダーは、壊れたバイト列（ChaCha8 で反転・切り詰め・差し込み・欄の書き換え）で panic せず、`Internal` を
/// 返さず、読めたものは書き直すと同じバイト列。形のエラー（マジックナンバー・バージョン・フラグ・格子 0・格子の数・長さ）はそれぞれ拒否する。
#[test]
fn the_reader_refuses_broken_tables() {
    let a = noise(8_000, 2, 10_000, 3);
    let p = params(3, true, 2_048);
    let good = table(&p, &a).to_canonical().unwrap();
    let set = |b: &mut Vec<u8>, at: usize, v: &[u8]| b[at..at + v.len()].copy_from_slice(v);
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("マジックナンバー", {
            let mut b = good.clone();
            b[0] ^= 1;
            b
        }),
        ("バージョン", {
            let mut b = good.clone();
            set(&mut b, 8, &2u32.to_le_bytes());
            b
        }),
        ("フラグ", {
            let mut b = good.clone();
            set(&mut b, 12, &2u32.to_le_bytes());
            b
        }),
        ("格子 0", {
            let mut b = good.clone();
            set(&mut b, 16, &0u64.to_le_bytes());
            b
        }),
        ("格子の数", {
            let mut b = good.clone();
            set(&mut b, 48, &99u64.to_le_bytes());
            b
        }),
        ("長さ", good[..good.len() - 8].to_vec()),
        ("短い", good[..10].to_vec()),
        ("大きい状態", {
            let mut b = good.clone();
            set(&mut b, 44, &u32::MAX.to_le_bytes());
            b
        }),
    ];
    for (name, b) in cases {
        assert!(
            matches!(
                StateTable::from_canonical(&b),
                Err(EngineError::Decode { .. })
            ),
            "{name}"
        );
    }
    let mut r = kura_engine::determinism::rng_at(77, 0, 0);
    for _ in 0..2_000 {
        let mut b = good.clone();
        for _ in 0..1 + r.next_u32() % 4 {
            let at = r.next_u32() as usize % b.len().max(1);
            match r.next_u32() % 4 {
                0 => b[at] ^= 1 << (r.next_u32() % 8),
                1 => b.truncate(at),
                2 => b.insert(at, r.next_u32() as u8),
                _ => {
                    if at + 8 <= b.len() {
                        b[at..at + 8].copy_from_slice(&r.next_u64().to_le_bytes());
                    }
                }
            }
            if b.is_empty() {
                break;
            }
        }
        match kura_test_support::testing::catch_own_panic(|| StateTable::from_canonical(&b)) {
            Err(at) => panic!("リーダーが panic した：{at}"),
            Ok(Ok(t)) => assert_eq!(t.to_canonical().unwrap(), b),
            Ok(Err(EngineError::Internal(m))) => panic!("Internal：{m}"),
            Ok(Err(_)) => {}
        }
    }
}
/// ストリームの生成側は、順でない窓・形の違う窓・長さを超える窓・終わりの長さの違いを `Internal` で拒否する。カーネルは形の合わない表を
/// 拒否する。組の幅がチャンネルの数を割り切らない処理は作れない。
#[test]
fn shapes_are_checked() {
    let limits = kura_engine::Limits::default();
    let cx = AnalyzeCx {
        mon: &NoMonitor,
        limits: &limits,
    };
    let p = params(0, false, 100);
    let m = || Arc::new(Iir1::new(2, &p.state(), 1.0, 1.0)) as Arc<dyn Stateful>;
    let x = [0.1f32; 10];
    let mut b = TableBuilder::new(m(), 100, Dim::Exact(20)).unwrap();
    assert!(matches!(
        b.feed(5, &[&x, &x], &cx),
        Err(EngineError::Internal(_))
    ));
    assert!(matches!(
        b.feed(0, &[&x], &cx),
        Err(EngineError::Internal(_))
    ));
    b.feed(0, &[&x, &x], &cx).unwrap();
    b.feed(10, &[&x, &x], &cx).unwrap();
    assert!(matches!(
        b.feed(20, &[&x[..1], &x[..1]], &cx),
        Err(EngineError::Internal(_))
    ));
    let b2 = TableBuilder::new(m(), 100, Dim::Exact(20)).unwrap();
    assert!(matches!(
        b2.finish_at(20, &cx),
        Err(EngineError::Internal(_))
    ));
    let t = b.finish_at(20, &cx).unwrap();
    assert_eq!(t.entries(), 1);
    let a = noise(8_000, 2, 21, 1);
    assert!(matches!(
        StatefulKernel::new(m(), 100, Arc::new(t.clone()), a),
        Err(EngineError::Internal(_))
    ));
    // 申告した格子と表の格子が違えば拒否する（Aligned の申告の外を読まない）
    let a20 = noise(8_000, 2, 20, 1);
    assert!(StatefulKernel::new(m(), 100, Arc::new(t.clone()), a20.clone()).is_ok());
    assert!(matches!(
        StatefulKernel::new(m(), 50, Arc::new(t), a20.clone()),
        Err(EngineError::Internal(_))
    ));
    // 範囲の外の組・チャンネル、そろっていない出力はエラー（panic しない）
    let p100 = params(0, false, 100);
    let k = kernel(&p100, &a20, table(&p100, &a20));
    let mut x = [0f32; 4];
    let mut y = [0f32; 3];
    assert!(k.render(2, 0, &mut x).is_err());
    assert!(k.render_lane(5, 0, &mut [&mut x[..]]).is_err());
    assert!(k.render_lane(0, 0, &mut [&mut x[..], &mut y[..]]).is_err());
    struct Odd;
    impl Stateful for Odd {
        fn channels(&self) -> usize {
            3
        }
        fn lane_width(&self) -> usize {
            2
        }
        fn state_len(&self) -> usize {
            1
        }
        fn after(&self) -> u64 {
            0
        }
        fn init(&self, _: usize, _: &mut [f64]) {}
        fn run(&self, _: usize, _: &mut [f64], _: u64, _: &Feed<'_>, _: &mut Outs<'_, '_>) {}
    }
    assert!(TableBuilder::new(Arc::new(Odd), 10, Dim::Exact(5)).is_err());
    // 過去が先読みより長い処理も作れる（M18 段 3。カーネルは格子の先頭より前を読む）
    struct Long;
    impl Stateful for Long {
        fn channels(&self) -> usize {
            1
        }
        fn lane_width(&self) -> usize {
            1
        }
        fn state_len(&self) -> usize {
            1
        }
        fn after(&self) -> u64 {
            3
        }
        fn history(&self) -> u64 {
            4
        }
        fn init(&self, _: usize, _: &mut [f64]) {}
        fn run(&self, _: usize, _: &mut [f64], _: u64, _: &Feed<'_>, _: &mut Outs<'_, '_>) {}
    }
    assert!(TableBuilder::new(Arc::new(Long), 10, Dim::Exact(5)).is_ok());
    // 系列を出さない処理の系列は拒否する
    assert!(matches!(
        k.render_series(0, 0, &mut [&mut x[..]]),
        Err(EngineError::Unsupported(_))
    ));
    assert_eq!(k.series_width(), 0);
    // 窓の形が違えば作らない
    let (p3, p4) = ([0f32; 3], [0f32; 4]);
    assert!(Feed::new(&[&p3[..], &p4[..]], 0).is_none());
    assert!(Feed::new(&[&p3[..]], 4).is_none());
    let one = [&p4[..]];
    let f = Feed::new(&one, 1).unwrap();
    assert_eq!((f.len(), f.past(), f.width()), (3, 1, 1));
    assert!(f.eaten(1).is_empty() && f.with_past(1).is_empty());
    // d 前のサンプル（窓の外は 0）
    let q = [1f32, 2.0, 3.0, 4.0];
    let one = [&q[..]];
    let f = Feed::new(&one, 1).unwrap();
    assert_eq!(f.back(0, 0, 0), 2.0);
    assert_eq!(f.back(0, 2, 1), 3.0);
    assert_eq!(f.back(0, 0, 1), 1.0);
    assert_eq!(f.back(0, 0, 2), 0.0);
    assert_eq!(f.back(0, 3, 0), 0.0);
    assert_eq!(f.back(1, 0, 0), 0.0);
}
