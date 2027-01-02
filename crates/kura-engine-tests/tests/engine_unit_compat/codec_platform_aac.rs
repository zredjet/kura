//! `codec/platform/aac.rs` から移設したブラックボックステスト（ADR-297）。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Arc;

use rand_chacha::rand_core::Rng;

use kura_engine::codec::CodecSet;
use kura_engine::codec::Tier;
use kura_engine::codec::formats::NONE;
use kura_engine::codec::platform::aac::*;
use kura_engine::codec::platform::*;
use kura_engine::error::EngineError;
use kura_engine::monitor::Monitor;
use kura_engine::monitor::{CancelAfter, NoMonitor};
use kura_engine::shape::Shape;
use kura_engine::value::Value;
use kura_engine::value::{Audio, AudioMeta};
use kura_test_support::testing::platform::{AacFault, FakeAacBackend, fake_m4a, fake_m4a_payload};

fn audio(rate: u32, planes: Vec<Vec<f32>>) -> Value {
    Value::Audio(Arc::new(
        Audio::new(
            rate,
            planes.into_iter().map(Arc::new).collect(),
            AudioMeta::default(),
        )
        .unwrap(),
    ))
}

fn set_with(b: FakeAacBackend) -> CodecSet {
    let mut set = CodecSet::pinned();
    set.add_encoder(Arc::new(PlatformAacEncoder::new(b)))
        .unwrap();
    set
}

/// 書いた m4a：PCM は修正してから 4,096 フレームずつ渡り、時刻は 0 になり、記録は Platform・R2 なし・環境つき。
#[test]
fn writes_m4a_with_zeroed_times() {
    let b = FakeAacBackend::new();
    let last = b.last_settings();
    let set = set_with(b);
    let frames: usize = 10_000;
    let left: Vec<f32> = (0..frames).map(|i| (i % 100) as f32 / 100.0).collect();
    let mut right = left.clone();
    right[0] = f32::NAN;
    right[1] = f32::INFINITY;
    right[2] = f32::NEG_INFINITY;
    right[3] = 3.5;
    let v = audio(48_000, vec![left.clone(), right.clone()]);
    let (bytes, stamp) = set
        .encode_bytes(&v, "m4a", &serde_json::json!({}), &NoMonitor)
        .unwrap();
    assert_eq!(
        (stamp.codec.as_str(), stamp.tier, stamp.reproducible),
        ("fake-aac-enc/1", Tier::Platform, false)
    );
    assert_eq!(stamp.env, Some(FakeAacBackend::default_env()));
    let s = last.lock().unwrap().unwrap();
    assert_eq!(
        s,
        AacSettings {
            rate: 48_000,
            channels: 2,
            channel_mask: 0x3,
            mode: AacMode::VbrConstrained,
            bitrate_kbps: 256,
            quality: 127,
        }
    );
    // 時刻は 0（ダミーの backend は 0 でない時刻を書く）
    let mut again = bytes.clone();
    assert_eq!(zero_mp4_times(&mut again), Ok(3));
    assert_eq!(again, bytes);
    let (got, chunks) = fake_m4a_payload(&bytes).unwrap();
    assert_eq!(chunks, frames.div_ceil(WRITE_FRAMES));
    right[0] = 0.0;
    right[1] = 1.0;
    right[2] = -1.0;
    assert_eq!(got, [left, right]);
    // JSON の記録に R2 なしと環境が出る
    let json = serde_json::to_value(&stamp).unwrap();
    assert_eq!(json["reproducible"], false);
    assert_eq!(json["env"]["tool"], "fake");
}

/// 設定：既定・明示した値・選べないビットレート・未知の値。
#[test]
fn options_are_checked_against_the_backend() {
    let b = FakeAacBackend::new();
    let last = b.last_settings();
    let set = set_with(b);
    let v = audio(48_000, vec![vec![0.1; 100]]);
    for (opts, want) in [
        (
            serde_json::json!({ "bitrate": 128 }),
            (AacMode::VbrConstrained, 128, 127),
        ),
        (
            serde_json::json!({ "mode": "cbr", "bitrate": 320 }),
            (AacMode::Cbr, 320, 127),
        ),
        (
            serde_json::json!({ "mode": "vbr", "quality": 90 }),
            (AacMode::Vbr, 256, 90),
        ),
        (
            serde_json::json!({ "mode": "abr" }),
            (AacMode::Abr, 256, 127),
        ),
    ] {
        set.encode_bytes(&v, "m4a", &opts, &NoMonitor).unwrap();
        let s = last.lock().unwrap().unwrap();
        assert_eq!((s.mode, s.bitrate_kbps, s.quality), want, "{opts}");
    }
    for bad in [
        serde_json::json!({ "bitrate": 100 }),
        serde_json::json!({ "bitrate": 1000 }),
        serde_json::json!({ "mode": "he" }),
        serde_json::json!({ "quality": 128 }),
        serde_json::json!({ "profile": "lc" }),
    ] {
        assert!(
            matches!(
                set.encode_bytes(&v, "m4a", &bad, &NoMonitor),
                Err(EngineError::Invalid(_))
            ),
            "{bad}"
        );
    }
    // 256 を選べない形では、256 以下で最大のもの
    let mut b = FakeAacBackend::new();
    b.bitrates = vec![32, 48, 64, 96];
    let last = b.last_settings();
    let set = set_with(b);
    set.encode_bytes(&v, "m4a", &serde_json::json!({}), &NoMonitor)
        .unwrap();
    assert_eq!(last.lock().unwrap().unwrap().bitrate_kbps, 96);
}

/// 書ける形：m4a・1〜8 チャンネル・backend のレート・空でない。範囲の外は次の段へ（`encoder` が選ばない）。
#[test]
fn can_encode_follows_the_backend() {
    let set = set_with(FakeAacBackend::new());
    let shape = |rate, channels, frames| Shape::Audio {
        rate,
        channels,
        frames: kura_engine::shape::Dim::Exact(frames),
    };
    let pick = |s: Shape| set.encoder("m4a", &s).map(|e| e.id());
    assert_eq!(pick(shape(48_000, 2, 10)), Some("fake-aac-enc/1"));
    assert_eq!(pick(shape(8_000, 8, 10)), Some("fake-aac-enc/1"));
    assert_eq!(pick(shape(96_000, 2, 10)), None);
    assert_eq!(pick(shape(48_000, 9, 10)), None);
    assert_eq!(pick(shape(48_000, 2, 0)), None);
    assert!(set.encoder("mp3", &shape(48_000, 2, 10)).is_none());
    let caps = set.format_caps("m4a").unwrap();
    assert_eq!(caps.write.len(), 1);
    assert_eq!(caps.write[0].meta, NONE);
    assert_eq!(caps.write[0].options.params.len(), 3);
}

/// 能力の表は backend の能力に従う（`writes_format` は既定の実装＝代表の形 × `can_encode`）：どのレート・チャンネルも
/// 書けない backend（AudioToolbox の問い合わせに失敗してレートの表が空など）なら「m4a を書ける」と出さない。代表の形の
/// どれか 1 つでも書ければ出る。
#[test]
fn caps_follow_the_backend() {
    let writable = |b: FakeAacBackend| {
        let set = set_with(b);
        let e = set.encoder_by_id("fake-aac-enc/1").unwrap().clone();
        let caps = set.format_caps("m4a").unwrap();
        assert_eq!(caps.writable(), e.writes_format("m4a"));
        assert!(!e.writes_format("mp3") && !e.writes_format("wav"));
        caps.writable()
    };
    assert!(writable(FakeAacBackend::new()));
    let mut b = FakeAacBackend::new();
    b.rates.clear();
    assert!(!writable(b));
    let mut b = FakeAacBackend::new();
    b.max_channels = 0;
    assert!(!writable(b));
    let mut b = FakeAacBackend::new();
    b.rates = vec![44_100];
    b.max_channels = 1;
    assert!(writable(b));
    // 書けない backend では、書こうとしても扱えない（能力の表と食い違わない）
    let mut b = FakeAacBackend::new();
    b.rates.clear();
    let set = set_with(b);
    assert!(matches!(
        set.encode_bytes(
            &audio(48_000, vec![vec![0.1; 100]]),
            "m4a",
            &serde_json::json!({}),
            &NoMonitor
        ),
        Err(EngineError::Unsupported(_))
    ));
}

/// 細かい窓（`step` フレームずつ）で値を流す生産者。
struct Choppy<'a> {
    audio: &'a Audio,
    info: kura_engine::audio::stream::StreamInfo,
    step: usize,
}

impl kura_engine::audio::stream::AudioProducer for Choppy<'_> {
    fn info(&self) -> &kura_engine::audio::stream::StreamInfo {
        &self.info
    }

    fn produce(
        &mut self,
        _spans: Option<&kura_engine::render::region::Spans>,
        sink: &mut dyn kura_engine::audio::stream::AudioSink,
        mon: &dyn Monitor,
    ) -> Result<(), EngineError> {
        sink.begin(&self.info)?;
        let mut at = 0usize;
        while at < self.audio.frames() {
            let end = (at + self.step).min(self.audio.frames());
            let planes = self.audio.read_planes(at, end)?;
            let views: Vec<&[f32]> = planes.iter().map(Vec::as_slice).collect();
            sink.feed(at as u64, &views, mon)?;
            at = end;
        }
        sink.finish()
    }
}

/// E43（M13 段 3）：ストリーミングで書いた m4a は、値を書いたものとバイト列・記録・値のダイジェストが同じ。窓の切り方によらず、
/// backend には先頭から 4,096 フレームずつ渡る。
#[test]
fn streamed_m4a_equals_encode() {
    let set = set_with(FakeAacBackend::new());
    for (channels, frames) in [(1usize, 1usize), (2, 4_096), (2, 10_000), (3, 70_001)] {
        let planes: Vec<Vec<f32>> = (0..channels)
            .map(|c| {
                (0..frames)
                    .map(|i| ((i * 3 + c) % 97) as f32 / 97.0)
                    .collect()
            })
            .collect();
        let v = audio(48_000, planes);
        let Value::Audio(a) = &v else { panic!() };
        let (want, stamp) = set
            .encode_bytes(&v, "m4a", &serde_json::json!({}), &NoMonitor)
            .unwrap();
        for step in [1_000usize, 4_096, 65_536] {
            let mut src = Choppy {
                audio: a,
                info: kura_engine::audio::stream::StreamInfo {
                    rate: 48_000,
                    channels,
                    frames: frames as u64,
                    meta: a.meta.clone(),
                },
                step,
            };
            let mut out = std::io::Cursor::new(Vec::new());
            let se = set
                .encode_stream(
                    &mut src,
                    "m4a",
                    &serde_json::json!({}),
                    &mut out,
                    &NoMonitor,
                )
                .unwrap();
            let got = out.into_inner();
            assert_eq!(got, want, "{channels} {frames} {step}");
            let mut fd = kura_engine::codec::FileDigest::new(got.len() as u64);
            fd.update(&got);
            assert_eq!(se.stamp(fd.finish().unwrap()), stamp);
            assert_eq!(se.value_digest, v.digest().unwrap());
            let (_, chunks) = fake_m4a_payload(&got).unwrap();
            assert_eq!(chunks, frames.div_ceil(WRITE_FRAMES));
        }
    }
}

/// 中止は 4,096 フレームの合間（1〜4 回目）。backend の失敗・大きすぎる出力・壊れた m4a はエラー。
#[test]
fn cancel_and_failures() {
    let v = audio(48_000, vec![vec![0.25; 20_000]]);
    for after in 1..=4 {
        let set = set_with(FakeAacBackend::new());
        assert!(
            matches!(
                set.encode_bytes(&v, "m4a", &serde_json::json!({}), &CancelAfter::new(after)),
                Err(EngineError::Canceled)
            ),
            "{after}"
        );
    }
    for (fault, check) in [
        (
            AacFault::Write(1, BackendError::Failed("x".into())),
            (|e: &EngineError| matches!(e, EngineError::Encode { .. })) as fn(&EngineError) -> bool,
        ),
        (AacFault::Finish(BackendError::Limit("x".into())), |e| {
            matches!(e, EngineError::Limit(_))
        }),
        (AacFault::Open(BackendError::Unsupported("x".into())), |e| {
            matches!(e, EngineError::Unsupported(_))
        }),
        (AacFault::Oversize, |e| {
            matches!(e, EngineError::Encode { .. })
        }),
        (AacFault::Broken, |e| {
            matches!(e, EngineError::Encode { .. })
        }),
    ] {
        let mut b = FakeAacBackend::new();
        b.fault = Some(fault.clone());
        let set = set_with(b);
        let err = set
            .encode_bytes(&v, "m4a", &serde_json::json!({}), &NoMonitor)
            .unwrap_err();
        assert!(check(&err), "{fault:?}: {err:?}");
    }
}

/// 上限：AAC の 1 フレーム 1 チャンネル 768 バイトから決めた値。
#[test]
fn max_output_bound() {
    assert_eq!(aac_max_output(0, 2), 4 * (768 * 2 + 16) + (1 << 20));
    assert_eq!(aac_max_output(1_024, 1), 5 * (768 + 16) + (1 << 20));
    assert_eq!(aac_max_output(u64::MAX, u16::MAX), u64::MAX);
}

/// 時刻の書き換え：バージョン 0・1、64 ビットの大きさ、終わりまでの大きさ 0、複数の trak。ほかのバイトは変えない。
#[test]
fn zero_times_in_handmade_boxes() {
    let m4a = fake_m4a(b"payload", 0xAABB_CCDD);
    let mut z = m4a.clone();
    assert_eq!(zero_mp4_times(&mut z), Ok(3));
    let diff = m4a.iter().zip(&z).filter(|(a, b)| a != b).count();
    assert!(diff > 0 && diff <= 8 + 8 + 16);
    assert!(z.windows(4).all(|w| w != [0xAA, 0xBB, 0xCC, 0xDD]));
    // moov のない・壊れた入力は Err
    assert!(zero_mp4_times(&mut b"\0\0\0\x08free".to_vec()).is_err());
    assert!(zero_mp4_times(&mut Vec::new()).is_err());
    assert!(zero_mp4_times(&mut b"\0\0\0\x04moov".to_vec()).is_err());
    let mut v2 = m4a.clone();
    // mvhd のバージョンを 2 にする
    let at = v2.windows(4).position(|w| w == b"mvhd").unwrap() + 4;
    v2[at] = 2;
    assert!(zero_mp4_times(&mut v2).is_err());
}

/// 壊れた入力（ChaCha8 で切る・書き換える）でも落ちず、Ok ならボックスの大きさの欄は変えていない。
#[test]
fn broken_boxes_never_panic() {
    let base = fake_m4a(&[7u8; 300], 0x1234_5678);
    let mut rng = kura_engine::determinism::rng(0x6d34_u64);
    for cut in 0..base.len() {
        let mut b = base[..cut].to_vec();
        let _ = zero_mp4_times(&mut b);
    }
    for _ in 0..5_000 {
        let mut b = base.clone();
        for _ in 0..1 + rng.next_u32() % 4 {
            let i = rng.next_u32() as usize % b.len();
            b[i] = rng.next_u32() as u8;
        }
        let before = b.clone();
        if zero_mp4_times(&mut b).is_ok() {
            assert_eq!(b.len(), before.len());
        }
    }
}
