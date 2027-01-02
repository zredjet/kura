//! `crates/kura-engine/src/codec/gif.rs` から移設したブラックボックス単体テスト（ADR-297）。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use kura_engine::codec::CodecSet;
use kura_engine::codec::gif::*;
use kura_engine::codec::{Decoder, Encoder};
use kura_engine::doc::DecodeOptions;
use kura_engine::error::EngineError;
use kura_engine::imaging::convert;
use kura_engine::limits::Limits;
use kura_engine::monitor::NoMonitor;
use kura_engine::testgen::InputGen;
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster, Value};
use kura_test_support::testfiles::{FileGen, GifFrame};
use serde_json::json;
use std::io::Cursor;
use std::sync::Arc;

fn decode(bytes: Vec<u8>) -> Value {
    let shape = GifCodec
        .shape(
            &mut Cursor::new(bytes.clone()),
            "gif",
            &DecodeOptions::default(),
            &Limits::default(),
        )
        .unwrap();
    let v = GifCodec
        .decode(
            &mut Cursor::new(bytes),
            "gif",
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    assert!(shape.admits(&v.shape()), "{shape:?} {:?}", v.shape());
    v
}

#[allow(clippy::too_many_arguments)]
fn frame(
    left: u16,
    top: u16,
    w: u16,
    h: u16,
    local_len: u16,
    transparent: Option<u8>,
    dispose: u8,
    interlaced: bool,
) -> GifFrame {
    GifFrame {
        left,
        top,
        w,
        h,
        local_len,
        transparent,
        dispose,
        delay: 3,
        interlaced,
    }
}

fn rgba_frames(v: &Value) -> Vec<Vec<u8>> {
    match v {
        Value::Image(i) => vec![convert::to_rgba8_rows(&i.px).unwrap()],
        Value::Frames(f) => f
            .frames()
            .iter()
            .map(|x| convert::to_rgba8_rows(&x.px).unwrap())
            .collect(),
        Value::Audio(_) | Value::Font(_) | Value::Lut(_) => panic!(),
    }
}

/// 参照：gif クレートで各フレームを RGBA に読み、ブラウザと同じ規則で重ねる（透明は描かない・Background は透明に・Previous は戻す）。
fn reference(bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut o = gif::DecodeOptions::new();
    o.set_color_output(gif::ColorOutput::RGBA);
    let mut d = o.read_info(Cursor::new(bytes)).unwrap();
    let (cw, ch) = (usize::from(d.width()), usize::from(d.height()));
    let mut canvas = vec![0u8; cw * ch * 4];
    let mut out = Vec::new();
    while let Some(f) = d.read_next_frame().unwrap() {
        let saved = canvas.clone();
        for y in 0..usize::from(f.height) {
            for x in 0..usize::from(f.width) {
                let (cx, cy) = (usize::from(f.left) + x, usize::from(f.top) + y);
                if cx >= cw || cy >= ch {
                    continue;
                }
                let s = &f.buffer[(y * usize::from(f.width) + x) * 4..][..4];
                if s[3] == 0 {
                    continue;
                }
                canvas[(cy * cw + cx) * 4..][..4].copy_from_slice(s);
            }
        }
        out.push(canvas.clone());
        match f.dispose {
            gif::DisposalMethod::Background => {
                for y in 0..usize::from(f.height) {
                    for x in 0..usize::from(f.width) {
                        let (cx, cy) = (usize::from(f.left) + x, usize::from(f.top) + y);
                        if cx < cw && cy < ch {
                            canvas[(cy * cw + cx) * 4..][..4].fill(0);
                        }
                    }
                }
            }
            gif::DisposalMethod::Previous => canvas = saved,
            _ => {}
        }
    }
    out
}

#[test]
fn frames_are_composited_like_browsers() {
    let cases = vec![
        // 大域パレット・透明・dispose の全部・画面の外にはみ出すフレーム・インターレース
        FileGen::Gif {
            w: 12,
            h: 9,
            global_len: 16,
            repeat: Some(0),
            frames: vec![
                frame(0, 0, 12, 9, 0, None, 1, false),
                frame(2, 1, 5, 4, 0, Some(3), 2, true),
                frame(6, 5, 8, 6, 0, Some(1), 3, false),
                frame(1, 1, 3, 3, 0, None, 0, true),
            ],
            seed: 1,
        },
        // 局所パレットあり
        FileGen::Gif {
            w: 10,
            h: 7,
            global_len: 4,
            repeat: Some(2),
            frames: vec![
                frame(0, 0, 10, 7, 8, None, 1, false),
                frame(3, 2, 4, 4, 0, Some(0), 2, false),
            ],
            seed: 2,
        },
        // 大域パレットなし、最初のフレームが画面より小さい
        FileGen::Gif {
            w: 9,
            h: 9,
            global_len: 0,
            repeat: None,
            frames: vec![
                frame(2, 2, 4, 4, 32, Some(5), 0, false),
                frame(0, 0, 9, 9, 2, None, 1, false),
            ],
            seed: 3,
        },
    ];
    for g in cases {
        let bytes = g.bytes().unwrap();
        assert_eq!(
            rgba_frames(&decode(bytes.clone())),
            reference(&bytes),
            "{g:?}"
        );
    }
}

/// パレットのまま表せるときだけ Indexed8（消す色が要れば透明な色を後ろに足す）。繰り返しの数の読み方。
#[test]
fn indexed_when_exact_and_repeat_counts() {
    let fmt = |g: FileGen| -> (PixelFormat, usize, u32) {
        match decode(g.bytes().unwrap()) {
            Value::Image(i) => (
                i.px.format(),
                i.px.palette().map_or(0, |p| p.colors.len()),
                u32::MAX,
            ),
            Value::Frames(f) => (
                f.frames()[0].px.format(),
                f.frames()[0].px.palette().map_or(0, |p| p.colors.len()),
                f.loop_count,
            ),
            Value::Audio(_) | Value::Font(_) | Value::Lut(_) => panic!(),
        }
    };
    let full = |dispose| frame(0, 0, 6, 6, 0, None, dispose, false);
    let g = |global_len, frames, repeat| FileGen::Gif {
        w: 6,
        h: 6,
        global_len,
        repeat,
        frames,
        seed: 4,
    };
    // 消す必要がない → 大域パレットそのまま
    assert_eq!(
        fmt(g(16, vec![full(1), full(1)], None)),
        (PixelFormat::Indexed8, 16, 1)
    );
    // 消す必要がある → 透明な色を足す
    assert_eq!(
        fmt(g(16, vec![full(1), full(2)], Some(0))),
        (PixelFormat::Indexed8, 17, 0)
    );
    // 256 色で足せない → Rgba8
    assert_eq!(
        fmt(g(256, vec![full(2), full(1)], Some(3))),
        (PixelFormat::Rgba8, 0, 4)
    );
    // 局所パレット → Rgba8
    assert_eq!(
        fmt(g(
            16,
            vec![full(1), frame(0, 0, 6, 6, 4, None, 1, false)],
            None
        ))
        .0,
        PixelFormat::Rgba8
    );
    // 1 フレームは画像
    assert_eq!(
        fmt(g(16, vec![full(0)], None)),
        (PixelFormat::Indexed8, 16, u32::MAX)
    );
}

/// 書いて読むと、色の数が収まる画像は色も透明も同じ。多い画像は減色して、決まったバイト列になる。
#[test]
fn round_trips_and_quantizes() {
    let set = CodecSet::pinned();
    for v in [
        InputGen::NoiseFrames {
            w: 11,
            h: 8,
            fmt: PixelFormat::Indexed8,
            count: 3,
            seed: 5,
        }
        .generate()
        .unwrap(),
        InputGen::Sprite {
            w: 9,
            h: 9,
            rect: kura_engine::geom::IRect::new(2, 3, 4, 4),
        }
        .generate()
        .unwrap(),
    ] {
        let (bytes, _) = set.encode_bytes(&v, "gif", &json!({}), &NoMonitor).unwrap();
        // GIF は透明な画素の色を持てないので、透明な画素は [0,0,0,0] にそろえて比べる
        let clear = |frames: Vec<Vec<u8>>| -> Vec<Vec<u8>> {
            frames
                .into_iter()
                .map(|mut f| {
                    for p in f.as_chunks_mut::<4>().0.iter_mut() {
                        if p[3] == 0 {
                            p.fill(0);
                        }
                    }
                    f
                })
                .collect()
        };
        assert_eq!(clear(rgba_frames(&decode(bytes))), clear(rgba_frames(&v)));
    }
    let many = InputGen::Noise {
        w: 40,
        h: 30,
        fmt: PixelFormat::Rgb8,
        seed: 6,
    }
    .generate()
    .unwrap();
    let (a, _) = set
        .encode_bytes(&many, "gif", &json!({}), &NoMonitor)
        .unwrap();
    let (b, _) = set
        .encode_bytes(&many, "gif", &json!({}), &NoMonitor)
        .unwrap();
    assert_eq!(a, b);
    let back = decode(a);
    let Value::Image(img) = back else { panic!() };
    assert!(img.px.palette().is_some_and(|p| p.colors.len() <= 256));
    // しきい値：アルファ 100 は既定（128）では透明、50 にすると不透明
    let half = Value::Image(Arc::new(Image {
        px: Raster::filled(2, 2, PixelFormat::Rgba8, None, &[9, 8, 7, 100]).unwrap(),
        meta: ImageMeta::default(),
    }));
    let alpha = |opts| {
        let (b, _) = set.encode_bytes(&half, "gif", &opts, &NoMonitor).unwrap();
        rgba_frames(&decode(b))[0][3]
    };
    assert_eq!(alpha(json!({})), 0);
    assert_eq!(alpha(json!({ "alphaThreshold": 50 })), 255);
    // 16 ビットは書けない
    let deep = InputGen::Noise {
        w: 2,
        h: 2,
        fmt: PixelFormat::Rgba16,
        seed: 1,
    }
    .generate()
    .unwrap();
    assert!(!GifCodec.can_encode("gif", &deep.shape()));
}

/// 壊れたファイルを `n` 個作って読み、自前のコードの panic がないこと、読めたものは形と内容が一致することを確認する。
/// （読めた数・拒否した数）を返す。
fn mutate_and_read(
    dec: &dyn Decoder,
    format: &str,
    good: &[u8],
    n: usize,
    seed: u64,
    limits: &Limits,
) -> (usize, usize) {
    use rand_chacha::rand_core::Rng;
    let mut r = kura_engine::determinism::rng(seed);
    let (mut ok, mut failed) = (0, 0);
    for _ in 0..n {
        let mut b = good.to_vec();
        for _ in 0..1 + r.next_u32() % 4 {
            let i = r.next_u32() as usize % b.len();
            b[i] = r.next_u32() as u8;
        }
        let res = kura_test_support::testing::catch_own_panic(|| {
            let s = dec.shape(
                &mut Cursor::new(b.clone()),
                format,
                &DecodeOptions::default(),
                limits,
            )?;
            limits.check(&s).map_err(EngineError::Limit)?;
            let v = dec.decode(
                &mut Cursor::new(b.clone()),
                format,
                &DecodeOptions::default(),
                limits,
                &NoMonitor,
            )?;
            if !s.admits(&v.shape()) {
                return Err(EngineError::Internal(format!(
                    "形と内容が違う：{s:?} {:?}",
                    v.shape()
                )));
            }
            Ok(v)
        });
        match res {
            Err(at) => panic!("自前のコードの panic：{at}"),
            Ok(Ok(_)) => ok += 1,
            Ok(Err(EngineError::Internal(m))) => panic!("{m}"),
            Ok(Err(_)) => failed += 1,
        }
    }
    (ok, failed)
}

/// 壊れたファイルは落ちずにエラー。自前のコード（計画・合成）の panic はテストの失敗にする。
#[test]
fn broken_files_are_errors() {
    let good = FileGen::Gif {
        w: 20,
        h: 16,
        global_len: 8,
        repeat: Some(0),
        frames: vec![
            frame(0, 0, 20, 16, 0, Some(2), 2, false),
            frame(4, 4, 30, 30, 16, None, 3, true),
        ],
        seed: 9,
    }
    .bytes()
    .unwrap();
    let tight = Limits {
        max_pixels: 1 << 14,
        max_frames: 8,
        ..Limits::default()
    };
    let (ok, failed) = mutate_and_read(&GifCodec, "gif", &good, 400, 3, &tight);
    assert!(ok > 10 && failed > 10, "ok {ok} failed {failed}");
}

/// 1 フレームでも繰り返しの拡張があればフレームの列。1 フレームで 1 回の列は書かない（読むと画像に戻るので）。
#[test]
fn single_frame_animations() {
    let set = CodecSet::pinned();
    let one = |plays: u32| {
        let Value::Frames(f) = (InputGen::NoiseFrames {
            w: 5,
            h: 4,
            fmt: PixelFormat::Indexed8,
            count: 1,
            seed: 3,
        })
        .generate()
        .unwrap() else {
            panic!()
        };
        let mut f = Arc::unwrap_or_clone(f);
        f.loop_count = plays;
        Value::Frames(Arc::new(f))
    };
    for plays in [0u32, 3] {
        let (bytes, _) = set
            .encode_bytes(&one(plays), "gif", &json!({}), &NoMonitor)
            .unwrap();
        let Value::Frames(back) = decode(bytes) else {
            panic!("{plays}")
        };
        assert_eq!((back.frames().len(), back.loop_count), (1, plays));
    }
    assert!(matches!(
        set.encode_bytes(&one(1), "gif", &json!({}), &NoMonitor),
        Err(EngineError::Unsupported(_))
    ));
}
