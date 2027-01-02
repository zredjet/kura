//! `crates/kura-engine/src/codec/png.rs` から移設したブラックボックス単体テスト（ADR-297）。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use kura_engine::codec::png::*;
use kura_engine::codec::{Decoder, exif, png_write};
use kura_engine::doc::DecodeOptions;
use kura_engine::error::EngineError;
use kura_engine::imaging::{composite, orient};
use kura_engine::limits::Limits;
use kura_engine::value::{Frames, PixelFormat, Raster, Value};
use std::sync::Arc;
const DEC_ID: &str = "png-rs-dec/2";
use kura_engine::codec::CodecSet;
use kura_engine::monitor::NoMonitor;
use kura_engine::testgen::InputGen;
use serde_json::json;
use std::io::Cursor;

fn round_trip(v: &Value, opts: serde_json::Value) -> Value {
    let set = CodecSet::pinned();
    let (bytes, stamp) = set.encode_bytes(v, "png", &opts, &NoMonitor).unwrap();
    assert_eq!(stamp.bytes as usize, bytes.len());
    let (back, dstamp) = set
        .decode(
            &mut Cursor::new(bytes),
            "png",
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(dstamp.codec, DEC_ID);
    back
}

/// すべての画素の形式で、書いて読むと同じ値に戻る（パレット・16 ビット・メタデータを含む。E2 の一部）。
#[test]
fn round_trips_every_pixel_format() {
    for fmt in PixelFormat::ALL {
        let Value::Image(img) = (InputGen::Noise {
            w: 300,
            h: 7,
            fmt,
            seed: 3,
        })
        .generate()
        .unwrap() else {
            panic!()
        };
        let mut img = Arc::unwrap_or_clone(img);
        img.meta.dpi = Some((144, 72));
        img.meta.text.insert("Software".into(), "Kura".into());
        img.meta.text.insert("Title".into(), "ドット".into());
        img.meta.icc = Some(Arc::new(vec![9, 8, 7]));
        let v = Value::Image(Arc::new(img));
        for c in ["fast", "balanced", "high"] {
            assert_eq!(
                round_trip(&v, json!({ "compression": c })),
                v,
                "{fmt:?} {c}"
            );
        }
    }
}

/// 同じ値からは同じバイト列ができる（R2）。
#[test]
fn encoding_is_deterministic() {
    let v = (InputGen::Noise {
        w: 517,
        h: 300,
        fmt: PixelFormat::Rgba8,
        seed: 4,
    })
    .generate()
    .unwrap();
    let set = CodecSet::pinned();
    let a = set.encode_bytes(&v, "png", &json!({}), &NoMonitor).unwrap();
    let b = set.encode_bytes(&v, "png", &json!({}), &NoMonitor).unwrap();
    assert_eq!(a.0, b.0);
    assert_eq!(a.1.file_digest, b.1.file_digest);
}

/// 1/2/4 ビットのグレー・パレットと、グレー・RGB の tRNS を正しく読む。
#[test]
fn decodes_low_bit_depths_and_trns() {
    // 2 ビットのグレー、4 画素：0,1,2,3 → 0,85,170,255。tRNS で 1 を透明に
    let mut bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut bytes, 4, 1);
        enc.set_color(png::ColorType::Grayscale);
        enc.set_depth(png::BitDepth::Two);
        enc.set_trns(vec![0u8, 1]);
        let mut w = enc.write_header().unwrap();
        w.write_image_data(&[0b0001_1011]).unwrap();
    }
    let (v, _) = CodecSet::pinned()
        .decode(
            &mut Cursor::new(bytes),
            "png",
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    let Value::Image(img) = v else { panic!() };
    assert_eq!(img.px.format(), PixelFormat::GrayA8);
    assert_eq!(
        img.px.to_rows().unwrap(),
        vec![0, 255, 85, 0, 170, 255, 255, 255]
    );

    // 8 ビットの RGB の tRNS（(1,2,3) を透明に）と、16 ビットのグレーの tRNS
    let mut bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut bytes, 2, 1);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_trns(vec![0u8, 1, 0, 2, 0, 3]);
        let mut w = enc.write_header().unwrap();
        w.write_image_data(&[1, 2, 3, 1, 2, 4]).unwrap();
    }
    let (v, _) = CodecSet::pinned()
        .decode(
            &mut Cursor::new(bytes),
            "png",
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    let Value::Image(img) = v else { panic!() };
    assert_eq!(img.px.to_rows().unwrap(), vec![1, 2, 3, 0, 1, 2, 4, 255]);
    let mut bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut bytes, 2, 1);
        enc.set_color(png::ColorType::Grayscale);
        enc.set_depth(png::BitDepth::Sixteen);
        enc.set_trns(vec![0x12u8, 0x34]);
        let mut w = enc.write_header().unwrap();
        w.write_image_data(&[0x12, 0x34, 0x12, 0x35]).unwrap();
    }
    let (v, _) = CodecSet::pinned()
        .decode(
            &mut Cursor::new(bytes),
            "png",
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    let Value::Image(img) = v else { panic!() };
    assert_eq!(img.px.format(), PixelFormat::GrayA16);
    assert_eq!(
        img.px.to_rows().unwrap(),
        vec![0x34, 0x12, 0, 0, 0x35, 0x12, 0xff, 0xff]
    );

    // 1 ビットのパレット（2 色、0 番は半透明）
    let mut bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut bytes, 9, 1);
        enc.set_color(png::ColorType::Indexed);
        enc.set_depth(png::BitDepth::One);
        enc.set_palette(vec![10u8, 20, 30, 40, 50, 60]);
        enc.set_trns(vec![128u8]);
        let mut w = enc.write_header().unwrap();
        w.write_image_data(&[0b1010_1010, 0b1000_0000]).unwrap();
    }
    let (v, _) = CodecSet::pinned()
        .decode(
            &mut Cursor::new(bytes),
            "png",
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    let Value::Image(img) = v else { panic!() };
    assert_eq!(img.px.format(), PixelFormat::Indexed8);
    assert_eq!(img.px.to_rows().unwrap(), vec![1, 0, 1, 0, 1, 0, 1, 0, 1]);
    assert_eq!(
        img.px.palette().unwrap().colors,
        vec![[10, 20, 30, 128], [40, 50, 60, 255]]
    );
}

/// 壊れたファイル・上限を超えるファイルは、落ちずにエラーになる（E25）。壊したあとで CRC を付け直し、
/// リーダーの検査の先（自前の行の展開・パレットの番号の確認）まで届かせる。panic を受け止めずに直接呼ぶ。
#[test]
fn broken_or_huge_files_are_errors() {
    use kura_test_support::testfiles::{FileGen, crc32};
    let set = CodecSet::pinned();
    let v = (InputGen::Noise {
        w: 64,
        h: 64,
        fmt: PixelFormat::Rgb8,
        seed: 5,
    })
    .generate()
    .unwrap();
    let (bytes, _) = set.encode_bytes(&v, "png", &json!({}), &NoMonitor).unwrap();
    let small = Limits {
        max_dim: 32,
        ..Limits::default()
    };
    assert!(matches!(
        set.decode(
            &mut Cursor::new(bytes.clone()),
            "png",
            &DecodeOptions::default(),
            &small,
            &NoMonitor
        ),
        Err(EngineError::Limit(_))
    ));
    // チャンクの内容だけを壊して CRC を付け直す
    fn mutate(bytes: &[u8], r: &mut rand_chacha::ChaCha8Rng) -> Vec<u8> {
        use rand_chacha::rand_core::Rng;
        let mut out = bytes.to_vec();
        let mut chunks = Vec::new();
        let mut o = 8usize;
        while o + 12 <= out.len() {
            let len = u32::from_be_bytes([out[o], out[o + 1], out[o + 2], out[o + 3]]) as usize;
            if o + 12 + len > out.len() {
                break;
            }
            chunks.push((o, len));
            o += 12 + len;
        }
        for _ in 0..1 + r.next_u32() % 4 {
            let (o, len) = chunks[r.next_u32() as usize % chunks.len()];
            if len > 0 {
                let i = o + 8 + r.next_u32() as usize % len;
                out[i] = r.next_u32() as u8;
            }
            let crc = crc32(&out[o + 4..o + 8 + len]);
            out[o + 8 + len..o + 12 + len].copy_from_slice(&crc.to_be_bytes());
        }
        out
    }
    let sources = [
        bytes,
        FileGen::Png {
            w: 23,
            h: 9,
            color: 3,
            depth: 4,
            interlace: true,
            palette_len: 11,
            trns: Some(vec![0, 128]),
            text: vec![],
            icc: None,
            phys: None,
            seed: 1,
            exif: None,
        }
        .bytes()
        .unwrap(),
        FileGen::Png {
            w: 17,
            h: 5,
            color: 0,
            depth: 2,
            interlace: false,
            palette_len: 0,
            trns: Some(vec![0, 1]),
            text: vec![("k".into(), "v".into())],
            icc: Some(vec![1; 100]),
            phys: Some((2835, 2835, 1)),
            seed: 2,
            exif: None,
        }
        .bytes()
        .unwrap(),
    ];
    let mut r = kura_engine::determinism::rng(9);
    let (mut ok, mut failed) = (0, 0);
    // IHDR の幅・高さが壊れても巨大な画像を読まないよう、上限を絞る（形を上限で確認する経路も通る）
    let tight = Limits {
        max_pixels: 1 << 16,
        max_meta_bytes: 1 << 16,
        ..Limits::default()
    };
    for src in &sources {
        for _ in 0..400 {
            let broken = mutate(src, &mut r);
            let shape = PngCodec.shape(
                &mut Cursor::new(broken.clone()),
                "png",
                &DecodeOptions::default(),
                &tight,
            );
            if !shape.is_ok_and(|s| tight.check(&s).is_ok()) {
                failed += 1;
                continue;
            }
            match PngCodec.decode(
                &mut Cursor::new(broken),
                "png",
                &DecodeOptions::default(),
                &tight,
                &NoMonitor,
            ) {
                Ok(_) => ok += 1,
                Err(_) => failed += 1,
            }
        }
    }
    // 壊し方が自前のコードまで届いている（読めるものも、壊れたと分かるものもある）
    assert!(ok > 50 && failed > 50, "ok {ok} failed {failed}");
}

/// インターレースの PNG は、同じ画素のインターレースなしの PNG と同じ値に読める（1/2/4/8/16 ビット、各色の種類）。
#[test]
fn interlaced_files_decode_to_the_same_value() {
    use kura_test_support::testfiles::FileGen;
    for (color, depth, palette_len) in [
        (0u8, 1u8, 0u16),
        (0, 2, 0),
        (0, 4, 0),
        (0, 16, 0),
        (2, 8, 0),
        (2, 16, 0),
        (3, 1, 2),
        (3, 4, 16),
        (3, 8, 200),
        (4, 8, 0),
        (6, 16, 0),
    ] {
        for (w, h) in [(1, 1), (7, 3), (13, 17), (33, 9)] {
            let make = |interlace| FileGen::Png {
                w,
                h,
                color,
                depth,
                interlace,
                palette_len,
                trns: None,
                text: vec![],
                icc: None,
                phys: None,
                seed: 7,
                exif: None,
            };
            let decode = |g: FileGen| {
                PngCodec
                    .decode(
                        &mut Cursor::new(g.bytes().unwrap()),
                        "png",
                        &DecodeOptions::default(),
                        &Limits::default(),
                        &NoMonitor,
                    )
                    .unwrap()
            };
            assert_eq!(
                decode(make(true)),
                decode(make(false)),
                "色 {color}・{depth} ビット・{w}×{h}"
            );
        }
    }
}

/// メタデータの上限：形だけ読むときは ICC を読まず、内容を読むときは上限を超える ICC で拒否する。
#[test]
fn metadata_is_bounded() {
    use kura_test_support::testfiles::FileGen;
    let bytes = FileGen::Png {
        w: 1,
        h: 1,
        color: 0,
        depth: 8,
        interlace: false,
        palette_len: 0,
        trns: None,
        text: vec![],
        icc: Some(vec![7; 5_000]),
        phys: None,
        seed: 1,
        exif: None,
    }
    .bytes()
    .unwrap();
    let small = Limits {
        max_meta_bytes: 1_000,
        ..Limits::default()
    };
    assert!(
        PngCodec
            .shape(
                &mut Cursor::new(bytes.clone()),
                "png",
                &DecodeOptions::default(),
                &small
            )
            .is_ok()
    );
    assert!(
        PngCodec
            .decode(
                &mut Cursor::new(bytes.clone()),
                "png",
                &DecodeOptions::default(),
                &small,
                &NoMonitor
            )
            .is_err()
    );
    let (v, _) = CodecSet::pinned()
        .decode(
            &mut Cursor::new(bytes),
            "png",
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    let Value::Image(img) = v else { panic!() };
    assert_eq!(img.meta.icc.as_deref().map(Vec::len), Some(5_000));
}

fn decode_with(d: &dyn Decoder, bytes: Vec<u8>) -> Result<Value, EngineError> {
    let shape = d.shape(
        &mut Cursor::new(bytes.clone()),
        "png",
        &DecodeOptions::default(),
        &Limits::default(),
    )?;
    let v = d.decode(
        &mut Cursor::new(bytes),
        "png",
        &DecodeOptions::default(),
        &Limits::default(),
        &NoMonitor,
    )?;
    // 形と内容は必ず一致する
    assert!(shape.admits(&v.shape()), "{shape:?} {:?}", v.shape());
    Ok(v)
}

fn frame(
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    dispose: u8,
    blend: u8,
) -> kura_test_support::testfiles::ApngFrame {
    kura_test_support::testfiles::ApngFrame {
        x,
        y,
        w,
        h,
        delay: (7, 100),
        dispose,
        blend,
    }
}

/// APNG の重ね方：SOURCE・OVER と、dispose の NONE・BACKGROUND・PREVIOUS を、画素ごとの素直な計算と照合する。
#[test]
fn apng_frames_are_composited_by_the_spec() {
    use kura_test_support::testfiles::FileGen;
    let frames = vec![
        frame(0, 0, 8, 6, 0, 0),
        frame(2, 1, 4, 3, 1, 0),
        frame(1, 2, 5, 3, 2, 1),
        frame(0, 0, 8, 6, 0, 1),
    ];
    let anim = FileGen::Apng {
        w: 8,
        h: 6,
        color: 6,
        palette_len: 0,
        trns: None,
        separate_default: false,
        plays: 3,
        frames: frames.clone(),
        exif: None,
        seed: 4,
        interlace: false,
    };
    let v = decode_with(&PngCodec, anim.bytes().unwrap()).unwrap();
    let Value::Frames(fr) = &v else {
        panic!("{v:?}")
    };
    assert_eq!(fr.frames().len(), 4);
    assert_eq!(fr.loop_count, 3);
    assert!(fr.frames().iter().all(|f| f.duration_ms == 70));
    // 参照：各フレームの画素を v1（既定の画像だけ）では読めないので、フレームごとの APNG を 1 枚ずつ作って読む
    let sub = |k: usize| -> Vec<u8> {
        let f = &frames[k];
        // フレーム k と同じ内容を持つ 1 フレームの APNG（既定の画像の外に置き、同じ番号 k で作る）
        let mut fs: Vec<kura_test_support::testfiles::ApngFrame> =
            (0..=k).map(|_| frame(0, 0, 1, 1, 0, 0)).collect();
        fs[k] = frame(0, 0, f.w, f.h, 0, 0);
        let one = FileGen::Apng {
            w: f.w.max(1),
            h: f.h.max(1),
            color: 6,
            palette_len: 0,
            trns: None,
            separate_default: true,
            plays: 0,
            frames: fs,
            exif: None,
            seed: 4,
            interlace: false,
        };
        let Value::Frames(x) = decode_with(&PngCodec, one.bytes().unwrap()).unwrap() else {
            panic!()
        };
        x.frames()[k].px.to_rows().unwrap()
    };
    let mut canvas = vec![0u8; 8 * 6 * 4];
    for (k, f) in frames.iter().enumerate() {
        let data = sub(k);
        let before = canvas.clone();
        for y in 0..f.h as usize {
            for x in 0..f.w as usize {
                let s = &data[(y * f.w as usize + x) * 4..][..4];
                let at = ((f.y as usize + y) * 8 + f.x as usize + x) * 4;
                if f.blend == 0 {
                    canvas[at..at + 4].copy_from_slice(s);
                } else {
                    composite::over(PixelFormat::Rgba8, &mut canvas[at..at + 4], s).unwrap();
                }
            }
        }
        assert_eq!(fr.frames()[k].px.to_rows().unwrap(), canvas, "フレーム {k}");
        for y in 0..f.h as usize {
            for x in 0..f.w as usize {
                let at = ((f.y as usize + y) * 8 + f.x as usize + x) * 4;
                match f.dispose {
                    1 => canvas[at..at + 4].fill(0),
                    2 => canvas[at..at + 4].copy_from_slice(&before[at..at + 4]),
                    _ => {}
                }
            }
        }
    }
}

/// パレットの APNG：番号のまま重ねられるときだけ Indexed8、ほかは Rgba8。どちらでも、広げた色は同じ。
#[test]
fn indexed_apng_stays_indexed_only_when_exact() {
    use kura_test_support::testfiles::FileGen;
    let make = |trns: Option<Vec<u8>>, frames: Vec<kura_test_support::testfiles::ApngFrame>| {
        FileGen::Apng {
            w: 6,
            h: 5,
            color: 3,
            palette_len: 8,
            trns,
            separate_default: false,
            plays: 0,
            frames,
            exif: None,
            seed: 9,
            interlace: false,
        }
    };
    let fmt_of = |g: &FileGen| match decode_with(&PngCodec, g.bytes().unwrap()).unwrap() {
        Value::Frames(f) => f.frames()[0].px.format(),
        _ => panic!(),
    };
    let clear_and_over = vec![frame(0, 0, 6, 5, 1, 0), frame(1, 1, 3, 3, 0, 1)];
    // 透明な色（番号 1）があり、半透明がない → Indexed8
    assert_eq!(
        fmt_of(&make(Some(vec![255, 0]), clear_and_over.clone())),
        PixelFormat::Indexed8
    );
    // 消すのに透明な色がない → Rgba8
    assert_eq!(
        fmt_of(&make(None, clear_and_over.clone())),
        PixelFormat::Rgba8
    );
    // 半透明の色を OVER で重ねる → Rgba8
    assert_eq!(
        fmt_of(&make(Some(vec![0, 128]), clear_and_over)),
        PixelFormat::Rgba8
    );
    // 半透明があっても SOURCE だけで消さないなら Indexed8
    let source_only = vec![frame(0, 0, 6, 5, 0, 0), frame(2, 0, 2, 5, 0, 0)];
    assert_eq!(
        fmt_of(&make(Some(vec![0, 128]), source_only)),
        PixelFormat::Indexed8
    );
    // Indexed8 で読んだものを広げると、同じ重ね方を RGBA で手計算したものと、見える画素で同じ
    // （消した画素は、消す色の番号のパレットの RGB とアルファ 0。仕様の透明な黒とは RGB だけ違う）
    let frames = vec![
        frame(0, 0, 6, 5, 1, 0),
        frame(1, 1, 3, 3, 2, 1),
        frame(2, 0, 3, 4, 0, 0),
    ];
    let g = make(Some(vec![255, 0]), frames.clone());
    let Value::Frames(idx) = decode_with(&PngCodec, g.bytes().unwrap()).unwrap() else {
        panic!()
    };
    assert_eq!(idx.frames()[0].px.format(), PixelFormat::Indexed8);
    let want = reference_frames(&g, 6, 5, &frames);
    for (k, f) in idx.frames().iter().enumerate() {
        assert_eq!(
            visible(kura_engine::imaging::convert::to_rgba8_rows(&f.px).unwrap()),
            visible(want[k].clone()),
            "{k}"
        );
    }
}

/// 完全に透明な画素の RGB を 0 にそろえる（見えず、後の合成にも効かない）。
fn visible(mut v: Vec<u8>) -> Vec<u8> {
    for p in v.as_chunks_mut::<4>().0.iter_mut() {
        if p[3] == 0 {
            p.fill(0);
        }
    }
    v
}

/// APNG の参照の合成：各フレームを 1 フレームの APNG として読んで RGBA に広げ、仕様どおりに RGBA で重ねる。
fn reference_frames(
    g: &kura_test_support::testfiles::FileGen,
    w: u32,
    h: u32,
    frames: &[kura_test_support::testfiles::ApngFrame],
) -> Vec<Vec<u8>> {
    use kura_test_support::testfiles::FileGen;
    let FileGen::Apng {
        color,
        palette_len,
        trns,
        seed,
        ..
    } = g.clone()
    else {
        panic!()
    };
    let sub = |k: usize| -> Vec<u8> {
        let f = &frames[k];
        let mut fs: Vec<kura_test_support::testfiles::ApngFrame> =
            (0..=k).map(|_| frame(0, 0, 1, 1, 0, 0)).collect();
        fs[k] = frame(0, 0, f.w, f.h, 0, 0);
        let one = FileGen::Apng {
            w: f.w,
            h: f.h,
            color,
            palette_len,
            trns: trns.clone(),
            separate_default: true,
            plays: 0,
            frames: fs,
            exif: None,
            seed,
            interlace: false,
        };
        let Value::Frames(x) = decode_with(&PngCodec, one.bytes().unwrap()).unwrap() else {
            panic!()
        };
        kura_engine::imaging::convert::to_rgba8_rows(&x.frames()[k].px).unwrap()
    };
    let (cw, ch) = (w as usize, h as usize);
    let mut canvas = vec![0u8; cw * ch * 4];
    let mut out = Vec::new();
    for (k, f) in frames.iter().enumerate() {
        let data = sub(k);
        let before = canvas.clone();
        for y in 0..f.h as usize {
            for x in 0..f.w as usize {
                let s = &data[(y * f.w as usize + x) * 4..][..4];
                let at = ((f.y as usize + y) * cw + f.x as usize + x) * 4;
                if f.blend == 0 {
                    canvas[at..at + 4].copy_from_slice(s);
                } else {
                    composite::over(PixelFormat::Rgba8, &mut canvas[at..at + 4], s).unwrap();
                }
            }
        }
        out.push(canvas.clone());
        for y in 0..f.h as usize {
            for x in 0..f.w as usize {
                let at = ((f.y as usize + y) * cw + f.x as usize + x) * 4;
                match f.dispose {
                    1 => canvas[at..at + 4].fill(0),
                    2 => canvas[at..at + 4].copy_from_slice(&before[at..at + 4]),
                    _ => {}
                }
            }
        }
    }
    let _ = ch;
    out
}

/// インターレースの APNG（部分フレームを含む）は、インターレースでない同じ画像と同じ値になる。
#[test]
fn interlaced_apng_matches_the_progressive_one() {
    use kura_test_support::testfiles::FileGen;
    for color in [2u8, 3, 6] {
        let make = |interlace| FileGen::Apng {
            w: 13,
            h: 11,
            color,
            palette_len: 12,
            trns: (color == 3).then(|| vec![255, 0]),
            separate_default: false,
            plays: 1,
            frames: vec![
                frame(0, 0, 13, 11, 1, 0),
                frame(2, 1, 5, 4, 0, 1),
                frame(3, 3, 9, 7, 2, 0),
            ],
            exif: None,
            seed: 6,
            interlace,
        };
        assert_eq!(
            decode_with(&PngCodec, make(true).bytes().unwrap()).unwrap(),
            decode_with(&PngCodec, make(false).bytes().unwrap()).unwrap(),
            "{color}"
        );
    }
}

/// tRNS は png クレートと同じ読み方：短いもの・PLTE より前のもの・IDAT より後ろのものは無視する。形と内容は一致し、旧バージョンと同じ値。
#[test]
fn odd_trns_chunks_follow_the_png_crate() {
    use kura_test_support::testfiles::{FileGen, crc32};
    let insert = |mut bytes: Vec<u8>, after: &[u8; 4], body: &[u8]| -> Vec<u8> {
        let at = bytes.windows(4).position(|w| w == after).unwrap() - 4;
        let len =
            u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) as usize;
        let end = at + 12 + len;
        let mut chunk = (body.len() as u32).to_be_bytes().to_vec();
        chunk.extend_from_slice(b"tRNS");
        chunk.extend_from_slice(body);
        let crc = crc32(&chunk[4..]);
        chunk.extend_from_slice(&crc.to_be_bytes());
        bytes.splice(end..end, chunk);
        bytes
    };
    let rgb = FileGen::Png {
        w: 4,
        h: 2,
        color: 2,
        depth: 8,
        interlace: false,
        palette_len: 0,
        trns: None,
        text: vec![],
        icc: None,
        phys: None,
        seed: 1,
        exif: None,
    }
    .bytes()
    .unwrap();
    for bytes in [
        insert(rgb.clone(), b"IHDR", &[0, 1]),
        insert(rgb.clone(), b"IDAT", &[0, 1, 0, 2, 0, 3]),
    ] {
        let now = decode_with(&PngCodec, bytes.clone()).unwrap();
        let old = decode_with(&PngDecoderV1, bytes).unwrap();
        assert_eq!(now, old);
        assert!(matches!(&now, Value::Image(i) if i.px.format() == PixelFormat::Rgb8));
    }
    // パレットの APNG：PLTE より前の tRNS は無視されるので、透明な色はない → 消すなら Rgba8
    let pal = FileGen::Apng {
        w: 10,
        h: 8,
        color: 3,
        palette_len: 8,
        trns: None,
        separate_default: false,
        plays: 0,
        frames: vec![frame(0, 0, 10, 8, 1, 0), frame(2, 1, 5, 4, 0, 0)],
        exif: None,
        seed: 3,
        interlace: false,
    }
    .bytes()
    .unwrap();
    let v = decode_with(&PngCodec, insert(pal, b"IHDR", &[0])).unwrap();
    let Value::Frames(f) = v else { panic!() };
    assert_eq!(f.frames()[0].px.format(), PixelFormat::Rgba8);
    assert_eq!(f.frames()[1].px.pixel(0, 0), Some(&[0u8, 0, 0, 0][..]));
}

/// 既定の画像がアニメの外ならフレームに数えない。既定の画像だけの APNG は 1 枚の画像。壊れた fcTL はエラー。
#[test]
fn apng_default_image_and_broken_control_chunks() {
    use kura_test_support::testfiles::FileGen;
    let base =
        |separate: bool, frames: Vec<kura_test_support::testfiles::ApngFrame>| FileGen::Apng {
            w: 4,
            h: 4,
            color: 2,
            palette_len: 0,
            trns: None,
            separate_default: separate,
            plays: 0,
            frames,
            exif: None,
            seed: 1,
            interlace: false,
        };
    let v = decode_with(
        &PngCodec,
        base(true, vec![frame(0, 0, 4, 4, 0, 0)]).bytes().unwrap(),
    )
    .unwrap();
    assert!(matches!(&v, Value::Frames(f) if f.frames().len() == 1));
    // 既定の画像だけの APNG も、acTL があればフレームの列（表示時間と繰り返しを失わない）
    let v = decode_with(
        &PngCodec,
        base(false, vec![frame(0, 0, 4, 4, 0, 0)]).bytes().unwrap(),
    )
    .unwrap();
    assert!(matches!(&v, Value::Frames(f) if f.frames().len() == 1));
    // 旧バージョンは既定の画像だけを読む
    let two = base(true, vec![frame(0, 0, 4, 4, 0, 0), frame(1, 1, 2, 2, 0, 0)]);
    assert!(matches!(
        decode_with(&PngDecoderV1, two.bytes().unwrap()).unwrap(),
        Value::Image(_)
    ));
    // キャンバスの外の fcTL、acTL と fcTL の数の食い違いはエラー
    let outside = base(true, vec![frame(3, 3, 2, 2, 0, 0)]);
    assert!(decode_with(&PngCodec, outside.bytes().unwrap()).is_err());
    let mut bytes = two.bytes().unwrap();
    let at = bytes.windows(4).position(|w| w == b"acTL").unwrap();
    bytes[at + 7] = 5;
    let crc = kura_engine::codec::zlib::crc32(&bytes[at..at + 12]);
    bytes[at + 12..at + 16].copy_from_slice(&crc.to_be_bytes());
    assert!(decode_with(&PngCodec, bytes).is_err());
}

/// eXIf の向きを画素に適用し、EXIF の向きは 1 にして運ぶ。形も向きを適用した大きさ。旧バージョンは eXIf を読まない。
#[test]
fn exif_orientation_is_applied() {
    use kura_test_support::testfiles::FileGen;
    let make = |exif: Option<Vec<u8>>| FileGen::Png {
        w: 5,
        h: 3,
        color: 2,
        depth: 8,
        interlace: false,
        palette_len: 0,
        trns: None,
        text: vec![],
        icc: None,
        phys: Some((3_780, 2_835, 1)),
        seed: 3,
        exif,
    };
    let plain = decode_with(&PngCodec, make(None).bytes().unwrap()).unwrap();
    let Value::Image(plain) = plain else { panic!() };
    let turned = decode_with(
        &PngCodec,
        make(Some(kura_engine::codec::exif::minimal(6, true)))
            .bytes()
            .unwrap(),
    )
    .unwrap();
    let Value::Image(turned) = turned else {
        panic!()
    };
    assert_eq!((turned.px.width(), turned.px.height()), (3, 5));
    assert_eq!(turned.px, orient::orient(&plain.px, 6, &NoMonitor).unwrap());
    assert_eq!(exif::orientation(turned.meta.exif.as_deref().unwrap()), 1);
    let old = decode_with(
        &PngDecoderV1,
        make(Some(kura_engine::codec::exif::minimal(6, true)))
            .bytes()
            .unwrap(),
    )
    .unwrap();
    let Value::Image(old) = old else { panic!() };
    assert_eq!(old.px, plain.px);
    assert!(old.meta.exif.is_none());
}

/// フレームの列を APNG に書いて読むと、同じ値に戻る（形式・パレット・表示時間・繰り返し・EXIF）。
#[test]
fn frames_round_trip_through_apng() {
    for fmt in [
        PixelFormat::Rgba8,
        PixelFormat::Indexed8,
        PixelFormat::Rgba16,
        PixelFormat::Gray8,
    ] {
        let Value::Frames(fr) = (InputGen::NoiseFrames {
            w: 9,
            h: 7,
            fmt,
            count: 3,
            seed: 2,
        })
        .generate()
        .unwrap() else {
            panic!()
        };
        let mut fr = Arc::unwrap_or_clone(fr);
        fr.loop_count = 2;
        fr.meta.exif = Some(Arc::new(kura_engine::codec::exif::minimal(1, false)));
        let durations = [10u32, 65_535, 1_234_567];
        let frames: Vec<(Raster, u32)> = fr
            .frames()
            .iter()
            .zip(durations)
            .map(|(f, d)| (f.px.clone(), d))
            .collect();
        let fr = Frames::full(frames, fr.meta.clone(), fr.loop_count).unwrap();
        let back = round_trip(&Value::Frames(Arc::new(fr.clone())), json!({}));
        let Value::Frames(back) = back else { panic!() };
        assert_eq!(back.loop_count, 2);
        assert_eq!(back.meta.exif, fr.meta.exif);
        let ms: Vec<u32> = back.frames().iter().map(|f| f.duration_ms).collect();
        // 65,535 ms までは同じ、それより長いと丸める
        assert_eq!(ms, vec![10, 65_535, 1_235_000], "{fmt:?}");
        for (a, b) in back.frames().iter().zip(fr.frames()) {
            assert_eq!(a.px, b.px, "{fmt:?}");
        }
    }
    assert_eq!(png_write::delay_fraction(0), (0, 1000));
    assert_eq!(png_write::delay_fraction(65_536), (6_554, 100));
    assert_eq!(png_write::delay_fraction(u32::MAX), (u16::MAX, 1));
}
