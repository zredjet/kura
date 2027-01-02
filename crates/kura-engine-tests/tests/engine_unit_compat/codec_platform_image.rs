//! `crates/kura-engine/src/codec/platform/image.rs` から移設したブラックボックス単体テスト（ADR-297）。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::atomic::Ordering;

use kura_engine::codec::CodecSet;
use kura_engine::codec::platform::image::*;
use kura_engine::codec::platform::*;
use kura_engine::codec::{Decoder, Tier, exif};
use kura_engine::doc::DecodeOptions;
use kura_engine::error::EngineError;
use kura_engine::imaging::orient::orient;
use kura_engine::limits::Limits;
use kura_engine::monitor::Monitor;
use kura_engine::monitor::{CancelAfter, NoMonitor};
use kura_engine::testgen::InputGen;
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster, Value};
use kura_test_support::testing::platform::{
    FakeImage, FakeImageBackend, ImageFault, premultiply_rows,
};
use std::io::Cursor;
use std::sync::Arc;

fn decode(b: FakeImageBackend, limits: &Limits, mon: &dyn Monitor) -> Result<Value, EngineError> {
    PlatformImageDecoder::new(b).decode(
        &mut Cursor::new(vec![1u8, 2, 3]),
        "heic",
        &DecodeOptions::default(),
        limits,
        mon,
    )
}

fn noise(w: u32, h: u32, fmt: PixelFormat, seed: u64) -> Raster {
    match (InputGen::Noise { w, h, fmt, seed }).generate() {
        Ok(Value::Image(img)) => img.px.clone(),
        other => panic!("{other:?}"),
    }
}

/// 8 ビットの戻しは、すべての組で vImage の文書の式（`(min(c, a)·255 + ⌊a/2⌋) / a`）と同じで、c ≤ a なら
/// `⌊(2·c·255 + a) / (2a)⌋` そのもの。
#[test]
fn unpremultiply_u8_matches_vimage_for_all_pairs() {
    for a in 0..=255u32 {
        for c in 0..=255u32 {
            let got = u32::from(unpremultiply_u8(c as u8, a as u8));
            let vimage = (c.min(a) * 255 + a / 2).checked_div(a).unwrap_or(0);
            assert_eq!(got, vimage, "c={c} a={a}");
            if a > 0 && c <= a {
                assert_eq!(got, (2 * c * 255 + a) / (2 * a), "c={c} a={a}");
            }
        }
    }
    assert_eq!(unpremultiply_u8(200, 255), 200);
    assert_eq!(unpremultiply_u8(9, 0), 0);
    assert_eq!(unpremultiply_u8(255, 1), 255);
}

/// 16 ビットの戻し：端の値と、ChaCha8 の組で、同じ形の式（u128 で計算）と一致し、範囲に収まり、c について単調。
/// ストレートの値を丸めてプレマルチプライドにしたものを戻すと、元の値の近く（誤差は 65535 / (2a) + 1 以下）。
#[test]
fn unpremultiply_u16_properties() {
    use rand_chacha::rand_core::Rng;
    let reference = |c: u16, a: u16| -> u16 {
        if a == 0 {
            0
        } else {
            let (c, a) = (u128::from(c.min(a)), u128::from(a));
            ((2 * c * 65_535 + a) / (2 * a)) as u16
        }
    };
    let mut rng = kura_engine::determinism::rng(0x5eed_u64);
    let mut pairs: Vec<(u16, u16)> = vec![
        (0, 0),
        (1, 0),
        (65_535, 65_535),
        (1, 1),
        (65_535, 1),
        (32_767, 65_535),
        (1, 65_535),
    ];
    for _ in 0..200_000 {
        let w = rng.next_u32();
        pairs.push(((w & 0xFFFF) as u16, (w >> 16) as u16));
    }
    for (c, a) in pairs {
        let got = unpremultiply_u16(c, a);
        assert_eq!(got, reference(c, a), "c={c} a={a}");
        if a > 0 && c < a {
            assert!(unpremultiply_u16(c + 1, a) >= got);
        }
        if a == 65_535 {
            assert_eq!(got, c);
        }
        if a > 0 {
            let straight = c;
            let pre = ((u32::from(straight) * u32::from(a) + 32_767) / 65_535) as u16;
            let back = unpremultiply_u16(pre, a);
            let tol = 65_535 / (2 * u32::from(a)) + 1;
            assert!(
                u32::from(back.abs_diff(straight)) <= tol,
                "s={straight} a={a} back={back}"
            );
        }
    }
}

/// バンドの戻しは画素ごとの式と同じ（アルファは変えず、アルファのない形式はそのまま）。
#[test]
fn unpremultiply_rows_by_format() {
    let mut ga8 = vec![100, 200, 7, 0, 255, 255];
    unpremultiply_rows(PixelFormat::GrayA8, &mut ga8);
    assert_eq!(ga8, [unpremultiply_u8(100, 200), 200, 0, 0, 255, 255]);
    let mut rgba16 = Vec::new();
    for v in [1000u16, 2000, 3000, 4000] {
        rgba16.extend_from_slice(&v.to_le_bytes());
    }
    unpremultiply_rows(PixelFormat::Rgba16, &mut rgba16);
    let got: Vec<u16> = rgba16
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    assert_eq!(
        got,
        [
            unpremultiply_u16(1000, 4000),
            unpremultiply_u16(2000, 4000),
            unpremultiply_u16(3000, 4000),
            4000
        ]
    );
    let mut rgb = vec![1, 2, 3];
    unpremultiply_rows(PixelFormat::Rgb8, &mut rgb);
    assert_eq!(rgb, [1, 2, 3]);
}

/// ストレートの画素はそのまま値になり、記録は Platform・再現を保証しない・backend の環境（CodecSet を通して）。
#[test]
fn straight_pixels_become_the_value() {
    for fmt in PixelFormat::ALL
        .into_iter()
        .filter(|f| *f != PixelFormat::Indexed8)
    {
        let px = noise(300, 270, fmt, 7);
        let alpha = if fmt.has_alpha() {
            PlatformAlpha::Straight
        } else {
            PlatformAlpha::None
        };
        let b = FakeImageBackend::new(FakeImage::still(&px, alpha));
        let counters = b.counters();
        let mut set = CodecSet::pinned();
        set.add_decoder(Arc::new(PlatformImageDecoder::new(b)))
            .unwrap();
        let (v, stamp) = set
            .decode(
                &mut Cursor::new(vec![0u8; 8]),
                "heic",
                &DecodeOptions::default(),
                &Limits::default(),
                &NoMonitor,
            )
            .unwrap();
        let Value::Image(img) = &v else {
            panic!("{v:?}")
        };
        assert_eq!(img.px, px, "{fmt:?}");
        assert_eq!(
            (stamp.codec.as_str(), stamp.tier, stamp.reproducible),
            ("fake-imageio-dec/1", Tier::Platform, false)
        );
        assert_eq!(stamp.env, Some(FakeImageBackend::default_env()));
        // 開いたハンドルはすべて閉じる（shape と decode で 2 回）
        assert_eq!(counters.opens.load(Ordering::Relaxed), 2);
        assert_eq!(counters.closes.load(Ordering::Relaxed), 2);
        // バンドは 256 行ずつ
        assert_eq!(counters.bands.load(Ordering::Relaxed), 2);
    }
}

/// プレマルチプライドは adapter がストレートに戻す（8・16 ビット、グレーと RGB）。
#[test]
fn premultiplied_pixels_are_unpremultiplied() {
    for fmt in [
        PixelFormat::GrayA8,
        PixelFormat::Rgba8,
        PixelFormat::GrayA16,
        PixelFormat::Rgba16,
    ] {
        let straight = noise(70, 40, fmt, 3);
        let mut pre = straight.to_rows().unwrap();
        premultiply_rows(fmt, &mut pre);
        let mut want = pre.clone();
        unpremultiply_rows(fmt, &mut want);
        let mut img = FakeImage::still(&straight, PlatformAlpha::Premultiplied);
        img.frames[0].0 = pre;
        let v = decode(FakeImageBackend::new(img), &Limits::default(), &NoMonitor).unwrap();
        let Value::Image(got) = v else { panic!() };
        assert_eq!(got.px.to_rows().unwrap(), want, "{fmt:?}");
    }
}

/// 向きは adapter が `imaging::orient` で適用し、形も向きを適用した大きさ。EXIF の向きは 1 にして運ぶ。ICC はそのまま。
#[test]
fn orientation_icc_and_exif() {
    let px = noise(5, 3, PixelFormat::Rgb8, 9);
    for o in 1..=8u8 {
        let mut img = FakeImage::still(&px, PlatformAlpha::None);
        img.orientation = o;
        img.icc = Some(vec![1, 2, 3, 4]);
        img.exif = Some(exif::minimal(u16::from(o), true));
        let dec = PlatformImageDecoder::new(FakeImageBackend::new(img));
        let shape = dec
            .shape(
                &mut Cursor::new(vec![0u8]),
                "heic",
                &DecodeOptions::default(),
                &Limits::default(),
            )
            .unwrap();
        let v = dec
            .decode(
                &mut Cursor::new(vec![0u8]),
                "heic",
                &DecodeOptions::default(),
                &Limits::default(),
                &NoMonitor,
            )
            .unwrap();
        assert!(shape.admits(&v.shape()), "{o}");
        let Value::Image(got) = v else { panic!() };
        assert_eq!(got.px, orient(&px, o, &NoMonitor).unwrap(), "{o}");
        assert_eq!(got.meta.icc.as_deref(), Some(&vec![1, 2, 3, 4]));
        assert_eq!(exif::orientation(got.meta.exif.as_deref().unwrap()), 1);
    }
    // 範囲の外の向きは 1
    let mut img = FakeImage::still(&px, PlatformAlpha::None);
    img.orientation = 9;
    let v = decode(FakeImageBackend::new(img), &Limits::default(), &NoMonitor).unwrap();
    let Value::Image(got) = v else { panic!() };
    assert_eq!(got.px, px);
}

/// フレームの列（HEICS・AVIS）：キャンバスいっぱいのフレームと表示時間・繰り返しの回数、各フレームにも向きを適用する。
#[test]
fn sequences_become_full_frames() {
    let a = noise(4, 6, PixelFormat::Rgba8, 1);
    let b = noise(4, 6, PixelFormat::Rgba8, 2);
    let mut img = FakeImage::still(&a, PlatformAlpha::Straight);
    img.frames = vec![(a.to_rows().unwrap(), 40), (b.to_rows().unwrap(), 70_001)];
    img.loop_count = 3;
    img.orientation = 6;
    let v = decode(FakeImageBackend::new(img), &Limits::default(), &NoMonitor).unwrap();
    let Value::Frames(fr) = v else { panic!() };
    assert!(fr.is_full());
    assert_eq!(fr.loop_count, 3);
    assert_eq!(
        fr.frames()
            .iter()
            .map(|f| (f.px.clone(), f.duration_ms))
            .collect::<Vec<_>>(),
        [
            (orient(&a, 6, &NoMonitor).unwrap(), 40),
            (orient(&b, 6, &NoMonitor).unwrap(), 70_001)
        ]
    );
}

/// フレームの列を値にしない形式（TIFF の複数のページなど）は、最初のフレームだけを 1 枚の画像として読む。
#[test]
fn multi_page_formats_read_the_first_frame() {
    let a = noise(4, 6, PixelFormat::Rgb8, 1);
    let b = noise(4, 6, PixelFormat::Rgb8, 2);
    let mut img = FakeImage::still(&a, PlatformAlpha::None);
    img.frames = vec![(a.to_rows().unwrap(), 0), (b.to_rows().unwrap(), 0)];
    let mut backend = FakeImageBackend::new(img);
    backend.formats = vec!["tiff", "heic"];
    let counters = backend.counters();
    let dec = PlatformImageDecoder::new(backend);
    let read = |format: &str| {
        dec.decode(
            &mut Cursor::new(vec![0u8]),
            format,
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap()
    };
    let Value::Image(got) = read("tiff") else {
        panic!()
    };
    assert_eq!(got.px, a);
    assert_eq!(counters.begins.load(Ordering::Relaxed), 1);
    assert!(matches!(read("heic"), Value::Frames(_)));
}

/// 上限を超える形は、展開（begin）も確保もせずに `Limit`。ICC・EXIF の予算も同じ。
#[test]
fn limits_are_checked_before_decoding() {
    let px = noise(64, 64, PixelFormat::Rgba8, 1);
    let small = Limits {
        max_pixels: 1_000,
        ..Limits::default()
    };
    let b = FakeImageBackend::new(FakeImage::still(&px, PlatformAlpha::Straight));
    let counters = b.counters();
    assert!(matches!(
        decode(b, &small, &NoMonitor),
        Err(EngineError::Limit(_))
    ));
    assert_eq!(counters.begins.load(Ordering::Relaxed), 0);
    assert_eq!(counters.closes.load(Ordering::Relaxed), 1);
    let mut img = FakeImage::still(&px, PlatformAlpha::Straight);
    img.icc = Some(vec![0; 600]);
    img.exif = Some(vec![0; 600]);
    let tight = Limits {
        max_meta_bytes: 1_000,
        ..Limits::default()
    };
    let b = FakeImageBackend::new(img);
    let counters = b.counters();
    assert!(matches!(
        decode(b, &tight, &NoMonitor),
        Err(EngineError::Limit(_))
    ));
    assert_eq!(counters.begins.load(Ordering::Relaxed), 0);
    // 入力のバイト列も max_value_bytes まで
    let b = FakeImageBackend::new(FakeImage::still(&px, PlatformAlpha::Straight));
    let tiny = Limits {
        max_value_bytes: 2,
        ..Limits::default()
    };
    assert!(matches!(
        decode(b, &tiny, &NoMonitor),
        Err(EngineError::Limit(_))
    ));
}

/// 中止：バンド・フレームの合間で、1〜4 回目の確認のどこでも止まる（E24 と同じ形）。
#[test]
fn cancels_between_bands() {
    let px = noise(20, 1_000, PixelFormat::Gray8, 1);
    for after in 1..=4 {
        let b = FakeImageBackend::new(FakeImage::still(&px, PlatformAlpha::None));
        let mon = CancelAfter::new(after);
        assert!(
            matches!(
                decode(b, &Limits::default(), &mon),
                Err(EngineError::Canceled)
            ),
            "{after}"
        );
    }
    // backend の中の中止（Swift のループが中止のコールバックを見た）も Canceled
    let mut b = FakeImageBackend::new(FakeImage::still(&px, PlatformAlpha::None));
    b.faults.push(ImageFault::Begin(BackendError::Canceled));
    assert!(matches!(
        decode(b, &Limits::default(), &NoMonitor),
        Err(EngineError::Canceled)
    ));
}

/// 壊れた形：展開した大きさ・形式が開いたときと違う、k 番目のバンドで失敗、HDR、大きさ 0、backend の規約違反。
#[test]
fn broken_shapes_are_errors() {
    let px = noise(30, 600, PixelFormat::Rgb8, 1);
    let run = |fault: ImageFault| {
        let mut b = FakeImageBackend::new(FakeImage::still(&px, PlatformAlpha::None));
        b.faults.push(fault);
        decode(b, &Limits::default(), &NoMonitor)
    };
    assert!(matches!(
        run(ImageFault::DecodedSize(30, 599)),
        Err(EngineError::Decode { .. })
    ));
    assert!(matches!(
        run(ImageFault::DecodedFormat(PixelFormat::Rgba8)),
        Err(EngineError::Decode { .. })
    ));
    assert!(matches!(
        run(ImageFault::Band(
            2,
            BackendError::Failed("切れたファイル".into())
        )),
        Err(EngineError::Decode { .. })
    ));
    assert!(matches!(
        run(ImageFault::Open(BackendError::Unsupported("PSD".into()))),
        Err(EngineError::Unsupported(_))
    ));
    assert!(matches!(
        run(ImageFault::IccLength(3)),
        Err(EngineError::Internal(_))
    ));
    let mut img = FakeImage::still(&px, PlatformAlpha::None);
    img.hdr = true;
    assert!(matches!(
        decode(FakeImageBackend::new(img), &Limits::default(), &NoMonitor),
        Err(EngineError::Unsupported(_))
    ));
    let mut img = FakeImage::still(&px, PlatformAlpha::None);
    img.width = 0;
    assert!(matches!(
        decode(FakeImageBackend::new(img), &Limits::default(), &NoMonitor),
        Err(EngineError::Decode { .. })
    ));
    // アルファのない形式をストレートと言う・パレットのまま返すのは、backend の規約違反
    let img = FakeImage::still(&px, PlatformAlpha::Straight);
    assert!(matches!(
        decode(FakeImageBackend::new(img), &Limits::default(), &NoMonitor),
        Err(EngineError::Internal(_))
    ));
    let mut img = FakeImage::still(&px, PlatformAlpha::None);
    img.format = PixelFormat::Indexed8;
    assert!(matches!(
        decode(FakeImageBackend::new(img), &Limits::default(), &NoMonitor),
        Err(EngineError::Internal(_))
    ));
}

/// 固定の段が `Unsupported` を返した変種（CMYK の JPEG）は Platform へ回り、ふつうの JPEG は固定の段が読む。
#[test]
fn falls_through_from_the_pinned_tier() {
    let cmyk =
        std::fs::read(kura_engine_tests::engine_root().join("fixtures/jpeg-cmyk.jpg")).unwrap();
    let px = noise(8, 8, PixelFormat::Rgb8, 1);
    let mut b = FakeImageBackend::new(FakeImage::still(&px, PlatformAlpha::None));
    b.formats = vec!["heic", "jpeg"];
    let mut set = CodecSet::pinned();
    set.add_decoder(Arc::new(PlatformImageDecoder::new(b)))
        .unwrap();
    let read = |bytes: Vec<u8>| {
        set.decode(
            &mut Cursor::new(bytes),
            "jpeg",
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        )
    };
    let (_, stamp) = read(cmyk).unwrap();
    assert_eq!(stamp.tier, Tier::Platform);
    let (rgb, _) = set
        .encode_bytes(
            &Value::Image(Arc::new(Image {
                px,
                meta: ImageMeta::default(),
            })),
            "jpeg",
            &serde_json::json!({}),
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(read(rgb).unwrap().1.tier, Tier::Pinned);
}
