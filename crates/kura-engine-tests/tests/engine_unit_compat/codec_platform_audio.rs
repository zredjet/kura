//! `codec/platform/audio.rs` の FakeAudioBackend 依存ブラックボックステスト（ADR-297）。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use kura_engine::codec::platform::audio::*;
use kura_engine::codec::platform::*;
use kura_engine::codec::{CodecSet, Decoder, Tier};
use kura_engine::doc::DecodeOptions;
use kura_engine::error::EngineError;
use kura_engine::limits::Limits;
use kura_engine::monitor::{CancelAfter, Monitor, NoMonitor};
use kura_engine::value::{AudioSource, Value};
use kura_test_support::testing::platform::{AudioFault, FakeAudio, FakeAudioBackend};
use std::io::Cursor;
use std::sync::Arc;
use std::sync::atomic::Ordering;

fn planes(channels: usize, frames: usize) -> Vec<Vec<f32>> {
    (0..channels)
        .map(|c| {
            (0..frames)
                .map(|i| ((i * 7 + c * 13) % 1000) as f32 / 1000.0 - 0.5)
                .collect()
        })
        .collect()
}
fn decode_bytes(
    b: FakeAudioBackend,
    bytes: Vec<u8>,
    format: &str,
    limits: &Limits,
    mon: &dyn Monitor,
) -> Result<Value, EngineError> {
    PlatformAudioDecoder::new(b).decode(
        &mut Cursor::new(bytes),
        format,
        &DecodeOptions::default(),
        limits,
        mon,
    )
}
fn decode(b: FakeAudioBackend, limits: &Limits, mon: &dyn Monitor) -> Result<Value, EngineError> {
    decode_bytes(b, vec![0u8; 4], "m4a", limits, mon)
}
/// PCM はそのまま値になる（backend が 1 回に書く数が求めた数より少なくても続けて読む）。記録は Platform・環境つき。
#[test]
fn pcm_becomes_the_value() {
    for (channels, frames, chunk) in [(1, 10, 0), (2, 200_000, 0), (6, 70_000, 1_000), (3, 1, 0)] {
        let data = planes(channels, frames);
        let mut fake = FakeAudio::new(48_000, data.clone());
        fake.chunk = chunk;
        let b = FakeAudioBackend::new(fake);
        let counters = b.counters();
        let mut set = CodecSet::pinned();
        set.add_decoder(Arc::new(PlatformAudioDecoder::new(b)))
            .unwrap();
        let (v, stamp) = set
            .decode(
                &mut Cursor::new(vec![0u8; 4]),
                "m4a",
                &DecodeOptions::default(),
                &Limits::default(),
                &NoMonitor,
            )
            .unwrap();
        let Value::Audio(a) = &v else { panic!("{v:?}") };
        assert_eq!(a.rate(), 48_000);
        let got: Vec<Vec<f32>> = a.to_planes().unwrap().iter().map(|p| p.to_vec()).collect();
        assert_eq!(got, data);
        assert_eq!(
            a.meta.source,
            Some(AudioSource {
                bits: 16,
                float: false,
                rate: 48_000
            })
        );
        assert_eq!(
            (stamp.codec.as_str(), stamp.tier, stamp.reproducible),
            ("fake-audiotoolbox-dec/1", Tier::Platform, false)
        );
        assert_eq!(stamp.env, Some(FakeAudioBackend::default_env()));
        assert_eq!(
            counters.opens.load(Ordering::Relaxed),
            counters.closes.load(Ordering::Relaxed)
        );
    }
    // 申告した元の形式はそのまま
    let mut fake = FakeAudio::new(8_000, planes(1, 4));
    fake.source = Some(AudioSource {
        bits: 24,
        float: false,
        rate: 8_000,
    });
    let Value::Audio(a) =
        decode(FakeAudioBackend::new(fake), &Limits::default(), &NoMonitor).unwrap()
    else {
        panic!()
    };
    assert_eq!(a.meta.source.map(|s| s.bits), Some(24));
}
/// 形と内容の照合：短い・長い内容は壊れたファイル。backend が求めた数より多く書いたら内部エラー。
#[test]
fn length_must_match_the_header() {
    let data = planes(2, 1_000);
    let mut short = FakeAudio::new(44_100, data.clone());
    short.declared_frames = Some(1_001);
    assert!(matches!(
        decode(FakeAudioBackend::new(short), &Limits::default(), &NoMonitor),
        Err(EngineError::Decode { .. })
    ));
    let mut long = FakeAudio::new(44_100, data.clone());
    long.declared_frames = Some(999);
    assert!(matches!(
        decode(FakeAudioBackend::new(long), &Limits::default(), &NoMonitor),
        Err(EngineError::Decode { .. })
    ));
    let mut b = FakeAudioBackend::new(FakeAudio::new(44_100, data.clone()));
    b.faults.push(AudioFault::Overrun);
    assert!(matches!(
        decode(b, &Limits::default(), &NoMonitor),
        Err(EngineError::Internal(_))
    ));
    let mut b = FakeAudioBackend::new(FakeAudio::new(44_100, planes(2, 200_000)));
    b.faults.push(AudioFault::Read(
        1,
        BackendError::Failed("壊れたパケット".into()),
    ));
    assert!(matches!(
        decode(b, &Limits::default(), &NoMonitor),
        Err(EngineError::Decode { .. })
    ));
    let mut b = FakeAudioBackend::new(FakeAudio::new(44_100, data));
    b.faults.push(AudioFault::Open(BackendError::Unsupported(
        "Ogg Vorbis".into(),
    )));
    assert!(matches!(
        decode(b, &Limits::default(), &NoMonitor),
        Err(EngineError::Unsupported(_))
    ));
    let mut zero = FakeAudio::new(44_100, planes(1, 4));
    zero.rate = 0;
    assert!(matches!(
        decode(FakeAudioBackend::new(zero), &Limits::default(), &NoMonitor),
        Err(EngineError::Decode { .. })
    ));
}
/// 上限を超える形は、確保も読み取りもせずに `Limit`（申告の長さが巨大でも確保しない）。
#[test]
fn limits_are_checked_before_allocating() {
    let mut huge = FakeAudio::new(48_000, planes(2, 10));
    huge.declared_frames = Some(u64::MAX / 2);
    let b = FakeAudioBackend::new(huge);
    let counters = b.counters();
    assert!(matches!(
        decode(b, &Limits::default(), &NoMonitor),
        Err(EngineError::Limit(_))
    ));
    assert_eq!(counters.reads.load(Ordering::Relaxed), 0);
    let many = FakeAudio::new(48_000, planes(40, 4));
    assert!(matches!(
        decode(FakeAudioBackend::new(many), &Limits::default(), &NoMonitor),
        Err(EngineError::Limit(_))
    ));
}
/// 中止：チャンクの合間の 1〜4 回目の確認のどこでも止まる。backend の中の中止も Canceled。
#[test]
fn cancels_between_chunks() {
    for after in 1..=4 {
        let b = FakeAudioBackend::new(FakeAudio::new(48_000, planes(2, 300_000)));
        assert!(
            matches!(
                decode(b, &Limits::default(), &CancelAfter::new(after)),
                Err(EngineError::Canceled)
            ),
            "{after}"
        );
    }
    let mut b = FakeAudioBackend::new(FakeAudio::new(48_000, planes(2, 300_000)));
    b.faults.push(AudioFault::Read(2, BackendError::Canceled));
    assert!(matches!(
        decode(b, &Limits::default(), &NoMonitor),
        Err(EngineError::Canceled)
    ));
}
/// タグ・ループ点は固定の段のパーサーでコンテナから読む（Ogg Opus の OpusTags）。読めないコンテナはタグなしで失敗にしない。
#[test]
fn tags_come_from_the_container() {
    let opus =
        std::fs::read(kura_engine_tests::engine_root().join("fixtures/ogg-opus.ogg")).unwrap();
    let b = FakeAudioBackend::new(FakeAudio::new(48_000, planes(2, 48_000)));
    let Value::Audio(a) = decode_bytes(b, opus, "opus", &Limits::default(), &NoMonitor).unwrap()
    else {
        panic!()
    };
    assert!(
        a.meta.tags.keys().any(|k| k.starts_with("vorbis:")),
        "{:?}",
        a.meta.tags
    );
    let b = FakeAudioBackend::new(FakeAudio::new(48_000, planes(2, 10)));
    let Value::Audio(a) =
        decode_bytes(b, vec![1, 2, 3], "m4a", &Limits::default(), &NoMonitor).unwrap()
    else {
        panic!()
    };
    assert!(a.meta.tags.is_empty() && a.meta.loop_range.is_none());
}
