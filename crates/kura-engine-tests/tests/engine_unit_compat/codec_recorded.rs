//! `crates/kura-engine/src/codec/recorded.rs` から移設したブラックボックス単体テスト（ADR-297）。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use kura_engine::codec::recorded::*;
use kura_engine::codec::{CodecEnv, Tier};
use kura_engine::codec::{CodecSet, DecodeStamp, anchor};
use kura_engine::digest::Digest;
use kura_engine::doc::DecodeOptions;
use kura_engine::error::EngineError;
use kura_engine::error::Mismatch;
use kura_engine::limits::Limits;
use kura_engine::monitor::NoMonitor;
use kura_engine::testgen::InputGen;
use kura_engine::value::PixelFormat;
use kura_test_support::testing::FakePlatformDecoder;
use std::io::Cursor;
use std::sync::Arc;

fn noise() -> InputGen {
    InputGen::Noise {
        w: 5,
        h: 4,
        fmt: PixelFormat::Rgba8,
        seed: 11,
    }
}

/// 記録の JSON は読み戻せ、未知の項目は拒否する。アンカーがなければ書かない。
#[test]
fn records_round_trip_as_json() {
    let stamp = DecodeStamp {
        codec: "heic-fake-dec/1".into(),
        tier: Tier::Platform,
        reproducible: false,
        value_digest: Digest([2; 32]),
        env: Some(CodecEnv::new("macOS", "26.7 (25G229)")),
    };
    let mut rec = RecordedInput::new(Digest([1; 32]), "heic", DecodeOptions::default(), stamp);
    assert!(rec.needs_anchor());
    let json = serde_json::to_value(&rec).unwrap();
    assert!(json.get("anchor").is_none());
    assert_eq!(
        serde_json::from_value::<RecordedInput>(json.clone()).unwrap(),
        rec
    );
    rec.anchor = Some(Digest([3; 32]));
    let back: RecordedInput = serde_json::from_value(serde_json::to_value(&rec).unwrap()).unwrap();
    assert_eq!(back, rec);
    let mut extra = json;
    extra["extra"] = serde_json::json!(1);
    assert!(serde_json::from_value::<RecordedInput>(extra).is_err());
    let cx = rec.anchor_context();
    assert_eq!(cx.source, Some(Digest([1; 32])));
    assert_eq!(cx.format.as_deref(), Some("heic"));
}

/// 読む元がなければ内部エラー。食い違いは `into_matched` で `EngineError::Mismatch` になり、種類ごとに code が違う。
#[test]
fn no_source_is_internal_and_mismatch_codes_differ() {
    let codecs = CodecSet::pinned();
    let v = noise().generate().unwrap();
    let rec = RecordedInput::new(
        Digest::default(),
        "heic",
        DecodeOptions::default(),
        DecodeStamp {
            codec: "heic-fake-dec/1".into(),
            tier: Tier::Platform,
            reproducible: false,
            value_digest: v.digest().unwrap(),
            env: None,
        },
    );
    assert!(matches!(
        read_recorded(&codecs, &rec, None, None, &Limits::default(), &NoMonitor),
        Err(EngineError::Internal(_))
    ));
    let r = read_recorded(
        &codecs,
        &rec,
        None,
        Some(Source::Reader(&mut Cursor::new(vec![0u8; 3]))),
        &Limits::default(),
        &NoMonitor,
    )
    .unwrap();
    assert!(matches!(r.mismatch(), Some(Mismatch::DecoderGone { .. })));
    let e = r.into_matched().unwrap_err();
    assert_eq!(e.code(), "DecoderGone");
    let codes = [
        Mismatch::SourceChanged {
            codec: String::new(),
            expected: Digest::default(),
            got: Digest::default(),
        },
        Mismatch::DecoderGone {
            codec: String::new(),
        },
        Mismatch::AnchorBroken {
            reason: String::new(),
        },
    ]
    .map(|m| EngineError::Mismatch(m).code());
    assert_eq!(codes, ["SourceChanged", "DecoderGone", "AnchorBroken"]);
}

/// M16 段 10：外したリーダー（`RETIRED_DECODERS`。symphonia の Ogg Vorbis・AAC）で読んだバージョンの入力は、移したアンカー
/// （段 5 の移し替えのジョブが、そのリーダーで読んだ値で作ったもの）があればアンカーから作り直し、なければ
/// `DecoderGone`（元のファイルがあっても、今のリーダーでは読み直さない）。
#[test]
fn retired_decoders_rebuild_from_anchors_or_are_gone() {
    use kura_engine::codec::RETIRED_DECODERS;
    let codecs = CodecSet::pinned();
    let ogg = {
        let v = InputGen::AudioNoise {
            rate: 8_000,
            channels: 2,
            frames: 3_000,
            seed: 5,
        }
        .generate()
        .unwrap();
        codecs
            .encode_bytes(&v, "ogg", &serde_json::json!({}), &NoMonitor)
            .unwrap()
            .0
    };
    // 移し替えのジョブが作ったのと同じ形：外したリーダーの識別子の記録と、その値のアンカー（ここでは今のリーダーで読んだ値を
    // 外したリーダーの値とみなす）
    let (value, now) = codecs
        .decode(
            &mut Cursor::new(&ogg),
            "ogg",
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    for id in [
        "ogg-vorbis-symphonia-dec/3",
        "m4a-aac-symphonia-dec/2",
        "aac-adts-symphonia-dec/2",
    ] {
        assert!(RETIRED_DECODERS.contains(&id));
        let stamp = DecodeStamp {
            codec: id.into(),
            ..now.clone()
        };
        let source = Digest([9; 32]);
        let mut rec = RecordedInput::new(source, "ogg", DecodeOptions::default(), stamp);
        let (bytes, _) = anchor::write_verified(
            &value,
            &rec.decoded,
            &rec.anchor_context(),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap();
        // 台帳のキー（アンカーのファイルの内容のハッシュ。ここでは読む元を直に渡すので値は効かない）
        rec.anchor = Some(Digest([7; 32]));
        let r = read_recorded(
            &codecs,
            &rec,
            Some(Source::Reader(&mut Cursor::new(&bytes))),
            Some(Source::Reader(&mut Cursor::new(&ogg))),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap();
        let Recorded::Matched { input, origin } = r else {
            panic!("{id}：アンカーから作り直せない")
        };
        assert_eq!(origin, InputOrigin::Anchor, "{id}");
        assert_eq!(input.source, source, "{id}");
        assert_eq!(input.value.digest().unwrap(), now.value_digest, "{id}");
        // アンカーがなければ、元があってもリーダーがない
        let r = read_recorded(
            &codecs,
            &rec,
            None,
            Some(Source::Reader(&mut Cursor::new(&ogg))),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap();
        assert!(
            matches!(r.mismatch(), Some(Mismatch::DecoderGone { codec }) if codec == id),
            "{id}"
        );
    }
}

/// 元から読むとき、記録と同じなら元のハッシュを付けて返し、違えば今の値を添えて食い違いを返す。
#[test]
fn original_is_checked_against_the_record() {
    let fake = Arc::new(FakePlatformDecoder::new("heic-fake-dec/1", &["heic"], noise()).drifting());
    let mut codecs = CodecSet::pinned();
    codecs.add_decoder(fake.clone()).unwrap();
    let (_, stamp) = codecs
        .decode(
            &mut Cursor::new(b"x".to_vec()),
            "heic",
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    let rec = RecordedInput::new(Digest([5; 32]), "heic", DecodeOptions::default(), stamp);
    let r = read_recorded(
        &codecs,
        &rec,
        None,
        Some(Source::Reader(&mut Cursor::new(b"x".to_vec()))),
        &Limits::default(),
        &NoMonitor,
    )
    .unwrap();
    match r {
        Recorded::Mismatched {
            mismatch: Mismatch::SourceChanged { expected, got, .. },
            current: Some((v, s)),
        } => {
            assert_eq!(expected, rec.decoded.value_digest);
            assert_eq!(got, s.value_digest);
            assert_eq!(v.digest().unwrap(), got);
            assert_ne!(got, expected);
        }
        other => panic!("{other:?}"),
    }
}
