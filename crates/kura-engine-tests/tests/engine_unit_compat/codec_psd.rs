//! `crates/kura-engine/src/codec/psd.rs` から移設したブラックボックス単体テスト（ADR-297）。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use kura_engine::codec::Decoder;
use kura_engine::codec::psd::*;
use kura_engine::doc::DecodeOptions;
use kura_engine::error::EngineError;
use kura_engine::limits::Limits;
use kura_engine::monitor::NoMonitor;
use kura_engine::value::{Image, PixelFormat, Value};
use kura_test_support::testfiles::{FileGen, PsdGen};
use std::io::Cursor;
use std::sync::Arc;

fn base() -> PsdGen {
    PsdGen {
        w: 13,
        h: 7,
        mode: 3,
        depth: 8,
        extra_channels: 0,
        psb: false,
        compression: 1,
        layer_count: 0,
        merged_key: false,
        matted: false,
        real_merged: None,
        transparent_index: None,
        resolution: None,
        exif: None,
        seed: 5,
    }
}

fn decode(g: &PsdGen) -> Result<Value, EngineError> {
    let bytes = FileGen::Psd(g.clone()).bytes().unwrap();
    let shape = PsdCodec.shape(
        &mut Cursor::new(bytes.clone()),
        "psd",
        &DecodeOptions::default(),
        &Limits::default(),
    )?;
    let v = PsdCodec.decode(
        &mut Cursor::new(bytes),
        "psd",
        &DecodeOptions::default(),
        &Limits::default(),
        &NoMonitor,
    )?;
    assert!(shape.admits(&v.shape()), "{shape:?} {:?}", v.shape());
    Ok(v)
}

fn image(v: Value) -> Arc<Image> {
    match v {
        Value::Image(i) => i,
        _ => panic!(),
    }
}

/// 圧縮なしと RLE、PSD と PSB は同じ値。ZIP は読まない。
#[test]
fn compression_and_psb_give_the_same_value() {
    for (mode, depth) in [(3u16, 8u16), (3, 16), (1, 8), (1, 16), (2, 8), (0, 1)] {
        let g = PsdGen {
            mode,
            depth,
            ..base()
        };
        let raw = decode(&PsdGen {
            compression: 0,
            ..g.clone()
        })
        .unwrap();
        assert_eq!(decode(&g).unwrap(), raw, "{mode} {depth}");
        assert_eq!(
            decode(&PsdGen {
                psb: true,
                ..g.clone()
            })
            .unwrap(),
            raw,
            "{mode} {depth}"
        );
        assert!(matches!(
            decode(&PsdGen {
                compression: 2,
                ..g
            }),
            Err(EngineError::Unsupported(_))
        ));
    }
}

/// ビットマップは 1 が黒。インデックスはパレットと 1047 の透明の番号。16 ビットはビッグエンディアンから。
#[test]
fn modes_read_as_specified() {
    let bitmap = image(
        decode(&PsdGen {
            mode: 0,
            depth: 1,
            ..base()
        })
        .unwrap(),
    );
    assert_eq!(bitmap.px.format(), PixelFormat::Gray8);
    assert!(
        bitmap
            .px
            .to_rows()
            .unwrap()
            .iter()
            .all(|v| *v == 0 || *v == 255)
    );
    let bytes = FileGen::Psd(PsdGen {
        mode: 0,
        depth: 1,
        compression: 0,
        ..base()
    })
    .bytes()
    .unwrap();
    let first_bit = (bytes[bytes.len() - 2 * 7] >> 7) & 1;
    assert_eq!(
        bitmap.px.pixel(0, 0).unwrap()[0],
        if first_bit == 1 { 0 } else { 255 }
    );
    let idx = image(
        decode(&PsdGen {
            mode: 2,
            transparent_index: Some(3),
            ..base()
        })
        .unwrap(),
    );
    assert_eq!(idx.px.format(), PixelFormat::Indexed8);
    let pal = &idx.px.palette().unwrap().colors;
    assert_eq!(pal.len(), 256);
    assert_eq!(pal[3][3], 0);
    assert_eq!(pal[4][3], 255);
    let deep = image(
        decode(&PsdGen {
            depth: 16,
            compression: 0,
            ..base()
        })
        .unwrap(),
    );
    assert_eq!(deep.px.format(), PixelFormat::Rgb16);
}

/// 余分なチャンネルは、層の数が負か Mtrn があるときだけ合成のアルファ。下塗りなら戻し、下塗りでなければそのまま。
#[test]
fn transparency_and_white_matte() {
    let spot = image(
        decode(&PsdGen {
            extra_channels: 1,
            ..base()
        })
        .unwrap(),
    );
    assert_eq!(spot.px.format(), PixelFormat::Rgb8);
    let straight = image(
        decode(&PsdGen {
            extra_channels: 2,
            layer_count: -1,
            ..base()
        })
        .unwrap(),
    );
    assert_eq!(straight.px.format(), PixelFormat::Rgba8);
    // 下塗りなしは、そのままの値（チャンネル 0〜3 の乱数）
    let plain = image(
        decode(&PsdGen {
            extra_channels: 0,
            ..base()
        })
        .unwrap(),
    );
    assert_eq!(
        straight.px.pixel(5, 3).unwrap()[..3],
        plain.px.pixel(5, 3).unwrap()[..]
    );
    for depth in [8u16, 16] {
        let matted = image(
            decode(&PsdGen {
                extra_channels: 1,
                merged_key: true,
                matted: true,
                depth,
                ..base()
            })
            .unwrap(),
        );
        let straight = image(
            decode(&PsdGen {
                extra_channels: 1,
                merged_key: true,
                matted: false,
                depth,
                ..base()
            })
            .unwrap(),
        );
        // 戻した色は、下塗りの前の色と（四捨五入の範囲だけ）近い。アルファが 0 の画素は色も 0
        let rows = |i: &Image| -> Vec<u32> {
            let r = i.px.to_rows().unwrap();
            if depth == 16 {
                r.as_chunks::<2>()
                    .0
                    .iter()
                    .map(|b| u32::from(u16::from_le_bytes([b[0], b[1]])))
                    .collect()
            } else {
                r.iter().map(|b| u32::from(*b)).collect()
            }
        };
        let (m, s) = (rows(&matted), rows(&straight));
        let tol = if depth == 16 { 2 } else { 1 };
        for (pm, ps) in m.as_chunks::<4>().0.iter().zip(s.as_chunks::<4>().0.iter()) {
            assert_eq!(pm[3], ps[3]);
            if ps[3] == 0 {
                assert_eq!(&pm[..3], &[0, 0, 0]);
                continue;
            }
            // アルファが小さいと、下塗りの丸めの誤差が戻すときに大きくなる
            let bound = tol * (if depth == 16 { 65_535 } else { 255 }) / ps[3] + tol;
            for c in 0..3 {
                assert!(pm[c].abs_diff(ps[c]) <= bound, "{depth}: {pm:?} {ps:?}");
            }
        }
    }
}

/// 1057 が偽で層があれば読まない。1005 の単位・1058 の EXIF の向き（画素は回さず、向きを 1 に）。
#[test]
fn resources() {
    assert!(matches!(
        decode(&PsdGen {
            layer_count: 2,
            real_merged: Some(false),
            ..base()
        }),
        Err(EngineError::Unsupported(_))
    ));
    assert!(
        decode(&PsdGen {
            layer_count: 2,
            real_merged: Some(true),
            ..base()
        })
        .is_ok()
    );
    assert!(
        decode(&PsdGen {
            layer_count: 0,
            real_merged: Some(false),
            ..base()
        })
        .is_ok()
    );
    let inch = image(
        decode(&PsdGen {
            resolution: Some((72 << 16, 1)),
            ..base()
        })
        .unwrap(),
    );
    assert_eq!(inch.meta.dpi, Some((72, 72)));
    let cm = image(
        decode(&PsdGen {
            resolution: Some((100 << 16, 2)),
            ..base()
        })
        .unwrap(),
    );
    assert_eq!(cm.meta.dpi, Some((254, 254)));
    let turned = image(
        decode(&PsdGen {
            exif: Some(kura_engine::codec::exif::minimal(6, false)),
            ..base()
        })
        .unwrap(),
    );
    let plain = image(decode(&base()).unwrap());
    assert_eq!(turned.px, plain.px);
    assert_eq!(
        kura_engine::codec::exif::orientation(turned.meta.exif.as_deref().unwrap()),
        1
    );
}

/// 壊れたファイルは、自前のコードで落ちずにエラー（直接呼ぶ）。読めたときは形と内容が一致する。
#[test]
fn broken_files_are_errors() {
    use rand_chacha::rand_core::Rng;
    let mut r = kura_engine::determinism::rng(8);
    let tight = Limits {
        max_value_bytes: 1 << 20,
        max_dim: 4_096,
        max_meta_bytes: 1 << 16,
        ..Limits::default()
    };
    let (mut ok, mut failed) = (0, 0);
    for g in [
        base(),
        PsdGen {
            psb: true,
            extra_channels: 1,
            layer_count: -1,
            ..base()
        },
        PsdGen {
            mode: 2,
            compression: 0,
            transparent_index: Some(1),
            ..base()
        },
        PsdGen {
            depth: 16,
            merged_key: true,
            extra_channels: 1,
            matted: true,
            ..base()
        },
    ] {
        let good = FileGen::Psd(g).bytes().unwrap();
        for _ in 0..300 {
            let mut b = good.clone();
            for _ in 0..1 + r.next_u32() % 4 {
                let i = r.next_u32() as usize % b.len();
                b[i] = r.next_u32() as u8;
            }
            let shape = PsdCodec.shape(
                &mut Cursor::new(b.clone()),
                "psd",
                &DecodeOptions::default(),
                &tight,
            );
            match PsdCodec.decode(
                &mut Cursor::new(b),
                "psd",
                &DecodeOptions::default(),
                &tight,
                &NoMonitor,
            ) {
                Ok(v) => {
                    assert!(shape.unwrap().admits(&v.shape()));
                    ok += 1;
                }
                Err(_) => failed += 1,
            }
        }
    }
    assert!(ok > 100 && failed > 100, "ok {ok} failed {failed}");
}
