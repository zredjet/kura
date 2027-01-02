//! `codec/wav.rs` の FileGen 依存ブラックボックステスト（ADR-297）。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use kura_engine::codec::CodecSet;
use kura_engine::codec::Decoder;
use kura_engine::codec::wav::TEXT_MAX;
use kura_engine::codec::wav::WavCodec;
use kura_engine::doc::DecodeOptions;
use kura_engine::error::EngineError;
use kura_engine::limits::Limits;
use kura_engine::monitor::NoMonitor;
use kura_engine::value::{LoopRange, Marker, Value};
use serde_json::json;
use std::io::Cursor;
fn decode(bytes: Vec<u8>) -> Result<Value, EngineError> {
    WavCodec.decode(
        &mut Cursor::new(bytes),
        "wav",
        &DecodeOptions::default(),
        &Limits::default(),
        &NoMonitor,
    )
}

/// 同じ ID の cue を大量に並べ、長い labl を付けても、名前は複製されず、マーカーとメタデータの上限で止まる。
#[test]
fn cue_and_label_floods_are_bounded() {
    use kura_test_support::testfiles::FileGen;
    let cues: Vec<(u32, u32)> = (0..20_000)
        .map(|i| (i % 3, i % 50))
        .chain((0..20_000).map(|i| (100 + i, i % 50)))
        .collect();
    let labels: Vec<(u32, String)> = vec![
        (0, "x".repeat(100_000)),
        (1, "y".repeat(10)),
        (0, "dup".into()),
    ];
    let bytes = FileGen::Wav {
        tag: 1,
        bits: 16,
        channels: 1,
        rate: 8_000,
        frames: 50,
        extensible: false,
        smpl: None,
        cues,
        labels,
        info: vec![],
        unknown_size: false,
        seed: 1,
    }
    .bytes()
    .unwrap();
    let limits = Limits {
        max_markers: 1_000,
        ..Limits::default()
    };
    let (v, _) = CodecSet::pinned()
        .decode(
            &mut Cursor::new(bytes),
            "wav",
            &DecodeOptions::default(),
            &limits,
            &NoMonitor,
        )
        .unwrap();
    let Value::Audio(a) = v else { panic!() };
    assert!(a.meta.markers.len() <= 1_000);
    let total: usize = a.meta.markers.iter().map(|m| m.name.len()).sum();
    // 名前は上限の長さで切り、同じ ID は 1 回だけ
    assert!(total <= TEXT_MAX + 10, "{total}");
}
/// 上限を超えるサンプルレートは読む段階で拒否し、書くときもあふれずにエラーにする。
#[test]
fn extreme_rates_are_rejected_without_overflow() {
    use kura_test_support::testfiles::FileGen;
    let bytes = FileGen::Wav {
        tag: 3,
        bits: 32,
        channels: 1,
        rate: 0x4000_0000,
        frames: 4,
        extensible: false,
        smpl: None,
        cues: vec![],
        labels: vec![],
        info: vec![],
        unknown_size: false,
        seed: 1,
    }
    .bytes()
    .unwrap();
    assert!(matches!(decode(bytes.clone()), Err(EngineError::Limit(_))));
    let loose = Limits {
        max_sample_rate: u32::MAX,
        ..Limits::default()
    };
    let (v, _) = CodecSet::pinned()
        .decode(
            &mut Cursor::new(bytes),
            "wav",
            &DecodeOptions::default(),
            &loose,
            &NoMonitor,
        )
        .unwrap();
    assert!(matches!(
        CodecSet::pinned().encode_bytes(&v, "wav", &json!({}), &NoMonitor),
        Err(EngineError::Unsupported(_))
    ));
}
/// 自前のエンコーダが書かない形（64 ビットの浮動小数・拡張形式の浮動小数・大きさの分からない data・他のツールのメタデータ）を読む。
#[test]
fn reads_shapes_our_encoder_does_not_write() {
    use kura_test_support::testfiles::FileGen;
    let make = |tag, bits, extensible, unknown_size| FileGen::Wav {
        tag,
        bits,
        channels: 2,
        rate: 44_100,
        frames: 64,
        extensible,
        smpl: Some((4, 9)),
        cues: vec![(7, 2), (8, 60)],
        labels: vec![(8, "end".into())],
        info: vec![
            ("INAM".into(), "name".into()),
            ("ISBJ".into(), "subject".into()),
        ],
        unknown_size,
        seed: 5,
    };
    for (tag, bits, ext, unknown) in [
        (3u16, 64u16, false, false),
        (3, 32, true, false),
        (1, 24, true, true),
        (1, 8, false, true),
    ] {
        let v = decode(make(tag, bits, ext, unknown).bytes().unwrap()).unwrap();
        let Value::Audio(a) = v else { panic!() };
        assert_eq!((a.channels(), a.frames()), (2, 64), "{tag}/{bits}");
        assert!(
            a.to_planes()
                .unwrap()
                .iter()
                .all(|p| p.iter().all(|s| (-1.0..=1.0).contains(s)))
        );
        assert_eq!(a.meta.loop_range, Some(LoopRange { start: 4, end: 10 }));
        assert_eq!(
            a.meta.markers,
            vec![
                Marker {
                    pos: 2,
                    name: "".into()
                },
                Marker {
                    pos: 60,
                    name: "end".into()
                }
            ]
        );
        assert_eq!(a.meta.tags.get("title").map(String::as_str), Some("name"));
        assert_eq!(
            a.meta.tags.get("riff:ISBJ").map(String::as_str),
            Some("subject")
        );
    }
}
