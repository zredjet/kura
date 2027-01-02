//! `codec/caps.rs` の FakePlatform 依存ブラックボックステスト（ADR-297）。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use kura_engine::codec::caps::*;
use kura_engine::codec::{CodecEnv, CodecSet, Tier};
use kura_engine::shape::ValueKind;
use kura_engine::testgen::InputGen;
use kura_engine::value::PixelFormat;
use kura_test_support::testing::platform::{FakePlatformDecoder, FakePlatformEncoder};
use std::sync::Arc;
fn caps(set: &CodecSet, format: &str) -> FormatCaps {
    set.capabilities()
        .into_iter()
        .find(|c| c.format == format)
        .unwrap()
}

/// Platform のコーデックを足すと、固定の段の後ろに、再現を保証しないリーダー・ライターとして出る（環境の記録つき）。
#[test]
fn platform_codecs_follow_the_pinned_tier() {
    let env = CodecEnv::new("macOS", "26.7 (25G229)").with("imageio", "2784.6.4");
    let mut set = CodecSet::pinned();
    set.add_decoder(Arc::new(
        FakePlatformDecoder::new(
            "fake-imageio-dec/1",
            &["heic", "avif", "jpeg"],
            InputGen::Noise {
                w: 2,
                h: 2,
                fmt: PixelFormat::Rgb8,
                seed: 1,
            },
        )
        .with_env(env.clone()),
    ))
    .expect("足せる");
    set.add_encoder(Arc::new(
        FakePlatformEncoder::new("fake-aac-enc/1", &["m4a"]).with_env(env.clone()),
    ))
    .expect("足せる");
    let heic = caps(&set, "heic");
    assert_eq!(
        heic.read,
        [ReadCap {
            codec: "fake-imageio-dec/1",
            tier: Tier::Platform,
            reproducible: false,
            env: Some(env.clone()),
        }]
    );
    assert_eq!(heic.read_reproducible(), Some(false));
    // 固定の段が先、Platform は後ろ（CMYK の JPEG など、固定の段が拒否した変種だけが来る）
    let jpeg = caps(&set, "jpeg");
    assert_eq!(
        jpeg.read.iter().map(|r| r.tier).collect::<Vec<_>>(),
        [Tier::Pinned, Tier::Platform]
    );
    assert_eq!(jpeg.read_reproducible(), Some(true));
    let m4a = caps(&set, "m4a");
    let w = m4a.default_writer().expect("m4a を書ける");
    assert_eq!(
        (w.codec, w.tier, w.reproducible, w.kinds.as_slice()),
        (
            "fake-aac-enc/1",
            Tier::Platform,
            false,
            &[ValueKind::Audio][..]
        )
    );
    assert_eq!(w.env, Some(env));
    assert!(!caps(&set, "mp3").writable());
    // JSON に環境が出る（固定の段の行には env の項目がない）
    let json = serde_json::to_value(set.capabilities()).expect("JSON にできる");
    let rows = json.as_array().expect("配列");
    let png = rows.iter().find(|r| r["format"] == "png").expect("png");
    assert!(png["read"][0].get("env").is_none());
    let heic = rows.iter().find(|r| r["format"] == "heic").expect("heic");
    assert_eq!(heic["read"][0]["env"]["components"]["imageio"], "2784.6.4");
    assert_eq!(heic["read"][0]["tier"], "platform");
}
