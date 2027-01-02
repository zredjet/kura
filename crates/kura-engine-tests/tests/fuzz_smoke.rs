//! stable で回す、変異によるファズ（docs/editing.md §13）。`fuzz/`（cargo-fuzz、nightly）と同じ対象
//! （`testing::fuzz_decode`・`fuzz_encode`・`fuzz_document`・`fuzz_doc_parts`・`fuzz_peaks`・`fuzz_state_table`・`fuzz_model`・`fuzz_svg_text`・`fuzz_audio_source`・`fuzz_recipe`・`fuzz_inflate`・`fuzz_deflate`・`fuzz_png_write`・`fuzz_lzw`・`fuzz_icc`・`fuzz_eq_args`・`fuzz_dyn_args`・`fuzz_m19_args`・`fuzz_m20_args`・`fuzz_m21_args`・`fuzz_m22_args`・`fuzz_psd_layers`・`fuzz_m23_args`・`fuzz_m24_args`・`fuzz_m25_args`・`fuzz_font_decode`）を、シードのファイルに ChaCha8 で変異をかけて呼ぶ。
//! カバレッジは見ない。対象の名前は、デコーダは形式（`ogg`）、自前のエンコーダは `encode_<形式>`（`encode_ogg`）、
//! 文書は `document`、文書の部品（M12）は `doc_parts`、波形のレベルのリーダーは `peaks`（`fuzz/` では `decode_peaks`）、状態の表のリーダー（M17 段 1）は `state_table`、3D モデル（glb）は `model_glb`、
//! フォントを渡した SVG の文字は `svg_text`（`fuzz/` では `decode_svg_text`）、音声のソース（M13）は `audio_source`、
//! レシピのファイル（M14）は `recipe`、zlib・deflate の展開（M16 段 6）は `inflate`、圧縮（M16 段 7）は `deflate`、PNG の書き出し（M16 段 7）は `png_write`、GIF の LZW（M16 段 8）は `lzw`、
//! イコライザの引数（M17 段 9）は `eq_args`、ダイナミクスの引数（M18 段 6）は `dyn_args`、画像調整・効果・回転の引数（M19 段 8）は `m19_args`、分岐・合成・色変換の引数（M20 段 8）は `m20_args`、選択範囲とマスクの引数（M21 段 7）は `m21_args`、レイヤー合成・メタデータ・一括更新の引数（M22 段 7）は `m22_args`、PSD レイヤー読み書き（M22 段 7）は `psd_layers`、柔らかいブラシ・グラデーション・修正 6 種の引数（M23 段 7）は `m23_args`、変形 4 操作と選択範囲内変形の引数（M24 段 7）は `m24_args`、文字・図形・レイヤー効果の引数（M25 段 7）は `m25_args`、フォント復号（M25 段 7）は `font_decode`。
//!
//! - ふだんの `cargo test` では、対象ごとに決めた回数だけ回す（`quick`）。
//! - `KURA_FUZZ_SECS=60 cargo test --release -p kura-engine-tests --test suite fuzz_smoke:: -- --ignored` で、対象ごとに決めた秒数だけ回す。
//!   `KURA_FUZZ_ONLY=svg,wav` で対象を選べる。
//! - 見つけた入力は `target/fuzz-smoke/` に書き、テストを失敗にする。`replay` で流し直せる。

// 回した回数を stderr に出す（`--nocapture` で見る）
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr
)]

use std::path::PathBuf;
use std::sync::Arc;

use kura_engine::codec::CodecSet;
use kura_engine::doc::Graph;
use kura_engine::testgen::{InputGen, MetaGen};
use kura_engine::value::{LoopRange, PixelFormat};
use kura_engine::{NoMonitor, Value};
use kura_test_support::testfiles::{
    ApngFrame, AseCel, AseFrame, AseLayer, FileGen, GifFrame, PsdGen,
};
use kura_test_support::testing::{
    FuzzEncodeMeta, fuzz_audio_source, fuzz_decode, fuzz_deflate, fuzz_doc_parts, fuzz_document,
    fuzz_dyn_args, fuzz_encode, fuzz_encode_input, fuzz_encode_input_meta, fuzz_eq_args,
    fuzz_font_decode, fuzz_icc, fuzz_inflate, fuzz_lzw, fuzz_m19_args, fuzz_m20_args,
    fuzz_m21_args, fuzz_m22_args, fuzz_m23_args, fuzz_m24_args, fuzz_m25_args, fuzz_model,
    fuzz_peaks, fuzz_png_write, fuzz_psd_layers, fuzz_recipe, fuzz_state_table, fuzz_svg_text,
};
use rand_chacha::ChaCha8Rng;
use rand_chacha::rand_core::Rng;
use serde_json::json;

fn encoded(format: &'static str, v: &Value, opts: serde_json::Value) -> Vec<u8> {
    CodecSet::pinned()
        .encode_bytes(v, format, &opts, &NoMonitor)
        .unwrap()
        .0
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(kura_engine_tests::engine_root().join("fixtures").join(name)).unwrap()
}

/// 対象とシードのファイル。
fn targets() -> Vec<(&'static str, Vec<Vec<u8>>)> {
    let noise = |fmt| {
        InputGen::Noise {
            w: 23,
            h: 17,
            fmt,
            seed: 1,
        }
        .generate()
        .unwrap()
    };
    let frames = InputGen::NoiseFrames {
        w: 9,
        h: 7,
        fmt: PixelFormat::Indexed8,
        count: 3,
        seed: 2,
    }
    .generate()
    .unwrap();
    let mut with_exif = match noise(PixelFormat::Rgb8) {
        Value::Image(i) => (*i).clone(),
        _ => panic!(),
    };
    with_exif.meta.exif = Some(Arc::new(kura_engine::codec::exif::minimal(6, true)));
    with_exif.meta.icc = Some(Arc::new(vec![7; 100]));
    let with_exif = Value::Image(Arc::new(with_exif));
    let fr = |x, y, w, h, dispose, blend| ApngFrame {
        x,
        y,
        w,
        h,
        delay: (1, 10),
        dispose,
        blend,
    };
    let apng = |color, interlace| {
        FileGen::Apng {
            w: 12,
            h: 9,
            color,
            palette_len: 8,
            trns: (color == 3).then(|| vec![255, 0]),
            separate_default: false,
            plays: 2,
            frames: vec![
                fr(0, 0, 12, 9, 1, 0),
                fr(2, 1, 5, 4, 2, 1),
                fr(1, 1, 8, 6, 0, 1),
            ],
            exif: Some(kura_engine::codec::exif::minimal(3, false)),
            seed: 4,
            interlace,
        }
        .bytes()
        .unwrap()
    };
    let gf = |left, top, w, h, local_len, transparent, dispose, interlaced| GifFrame {
        left,
        top,
        w,
        h,
        local_len,
        transparent,
        dispose,
        delay: 3,
        interlaced,
    };
    let lay = |flags, kind, level, blend, opacity| AseLayer {
        flags,
        kind,
        level,
        blend,
        opacity,
    };
    let cel = |layer, kind, w, h| AseCel {
        layer,
        x: -1,
        y: 1,
        opacity: 200,
        z: 0,
        kind,
        w,
        h,
        link: 0,
        flip: false,
    };
    let ase = |depth| {
        FileGen::Aseprite {
            w: 12,
            h: 10,
            depth,
            flags: 3,
            transparent: 1,
            palette_len: 16,
            layers: vec![
                lay(1, 0, 0, 0, 255),
                lay(1, 1, 0, 2, 150),
                lay(1, 0, 1, 1, 200),
                lay(1, 2, 0, 0, 255),
            ],
            frames: vec![
                AseFrame {
                    duration: 40,
                    cels: vec![cel(0, 2, 12, 10), cel(2, 0, 6, 5), cel(3, 3, 3, 2)],
                },
                AseFrame {
                    duration: 60,
                    cels: vec![AseCel {
                        kind: 1,
                        ..cel(0, 1, 1, 1)
                    }],
                },
            ],
            tileset: Some((4, 4, 3)),
            tags: vec![("t".into(), 0, 1)],
            slices: vec![],
            seed: 5,
            opaque_palette: false,
        }
        .bytes()
        .unwrap()
    };
    // パレットの番号のまま描ける形（合成は通常・不透明度はすべて 255・パレットは不透明）。カバレッジで、ほかのシードからは
    // この経路（index_mode）に届いていなかった
    let ase_indexed = || {
        let opaque = |c: AseCel| AseCel { opacity: 255, ..c };
        FileGen::Aseprite {
            w: 12,
            h: 10,
            depth: 8,
            flags: 3,
            transparent: 1,
            palette_len: 16,
            layers: vec![
                lay(1, 0, 0, 0, 255),
                lay(1, 1, 0, 0, 255),
                lay(1, 0, 1, 0, 255),
                lay(1, 2, 0, 0, 255),
            ],
            frames: vec![
                AseFrame {
                    duration: 40,
                    cels: vec![
                        opaque(cel(0, 2, 12, 10)),
                        opaque(cel(2, 0, 6, 5)),
                        opaque(cel(3, 3, 3, 2)),
                    ],
                },
                AseFrame {
                    duration: 60,
                    cels: vec![opaque(AseCel {
                        kind: 1,
                        ..cel(0, 1, 1, 1)
                    })],
                },
            ],
            tileset: Some((4, 4, 3)),
            tags: vec![],
            slices: vec![],
            seed: 6,
            opaque_palette: true,
        }
        .bytes()
        .unwrap()
    };
    let psd = |g: PsdGen| FileGen::Psd(g).bytes().unwrap();
    let psd_base = PsdGen {
        w: 11,
        h: 7,
        mode: 3,
        depth: 8,
        extra_channels: 1,
        psb: false,
        compression: 1,
        layer_count: -1,
        merged_key: true,
        matted: true,
        real_merged: Some(true),
        transparent_index: None,
        resolution: Some((72 << 16, 1)),
        exif: Some(kura_engine::codec::exif::minimal(1, true)),
        seed: 6,
    };
    let wav_meta = InputGen::WithMeta {
        base: Box::new(InputGen::AudioNoise {
            rate: 8_000,
            channels: 2,
            frames: 300,
            seed: 7,
        }),
        meta: MetaGen {
            loop_range: Some(LoopRange {
                start: 10,
                end: 200,
            }),
            markers: vec![(5, "a".into())],
            tags: vec![("title".into(), "t".into())],
            ..MetaGen::default()
        },
    }
    .generate()
    .unwrap();
    let mut doc = Graph::new_single();
    doc.push_linear(
        "image.crop",
        1,
        json!({ "rect": { "x": 1, "y": 1, "w": 8, "h": 8 } }),
        3,
    )
    .unwrap();
    doc.push_linear("image.flip", 1, json!({ "axis": "vertical" }), 0)
        .unwrap();
    // 段 5 の画像の操作と描画
    let mut paint_doc = Graph::new_single();
    paint_doc
        .push_linear(
            "paint.actions",
            1,
            json!({ "actions": [
                { "type": "stroke", "tool": "pen", "color": { "rgba": [255, 0, 0, 200] }, "blend": "over",
                  "brush": { "shape": "circle", "size": 3 }, "pixelPerfect": true, "frame": 0,
                  "points": kura_engine::paint::PointList(vec![
                      kura_engine::geom::IPoint { x: 1, y: 1 },
                      kura_engine::geom::IPoint { x: 20, y: 9 },
                  ]).pack() },
                { "type": "fill", "at": { "x": 3, "y": 3 }, "color": { "rgba": [0, 0, 0, 0] }, "tolerance": 30,
                  "connectivity": "eight", "contiguous": true, "frame": 0 }
            ] }),
            0,
        )
        .unwrap();
    paint_doc
        .push_linear(
            "image.trim_alpha",
            1,
            json!({ "threshold": 0, "mode": "union" }),
            0,
        )
        .unwrap();
    let mut chain_doc = Graph::new_single();
    chain_doc
        .push_linear(
            "image.canvas",
            1,
            json!({ "rect": { "x": -2, "y": -2, "w": 30, "h": 20 }, "fill": null }),
            0,
        )
        .unwrap();
    chain_doc
        .push_linear(
            "image.resize",
            1,
            json!({ "width": { "scale": { "num": 3, "den": 2 } }, "height": "auto", "filter": "lanczos3" }),
            0,
        )
        .unwrap();
    chain_doc
        .push_linear("image.rotate90", 1, json!({ "turn": "ccw" }), 0)
        .unwrap();
    chain_doc
        .push_linear(
            "image.convert",
            1,
            json!({ "format": "indexed8", "colors": 7, "dither": "errorDiffusion", "matte": [255, 255, 255] }),
            0,
        )
        .unwrap();
    let mut sprite_doc = Graph::new_single();
    sprite_doc
        .push_linear(
            "sprite.split_grid",
            1,
            json!({ "grid": { "cellW": 4, "cellH": 4, "offsetX": 0, "offsetY": 0, "gapX": 1, "gapY": 0 },
                    "durationMs": 100, "skipEmpty": true }),
            0,
        )
        .unwrap();
    sprite_doc
        .push_linear(
            "sprite.pack_grid",
            1,
            json!({ "columns": 2, "gapX": 1, "gapY": 1, "fill": [1, 2, 3, 255] }),
            0,
        )
        .unwrap();
    // 段 7：自作の Ogg Vorbis の書き出し（見出しの 19 バイトで設定とメタデータ、残りは f32 のサンプル。testing::fuzz_encode）
    let sine_samples = |n: usize, step: f64| -> Vec<f32> {
        (0..n)
            .map(|i| (0.5 * kura_engine::math::sin(i as f64 * step)) as f32)
            .collect()
    };
    let mut noise_rng = kura_engine::determinism::rng(0x0E7C);
    let noise_samples: Vec<f32> = (0..256)
        .map(|_| (f64::from(noise_rng.next_u32()) / f64::from(u32::MAX) * 2.0 - 1.0) as f32)
        .collect();
    let mut odd_samples = sine_samples(64, 0.3);
    odd_samples.extend([
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        1e30,
        -1e-40,
        3.0,
        -0.0,
        f32::MIN_POSITIVE,
    ]);
    let encode_ogg = vec![
        // 44.1 kHz・2 ch・q5・4,410 フレーム（正弦波）
        fuzz_encode_input(5, 7, 2, 4_410, &sine_samples(400, 0.0628)),
        // 8 kHz・1 ch・q−1・3,000 フレーム（雑音）
        fuzz_encode_input(-1, 0, 1, 3_000, &noise_samples),
        // 96 kHz・6 ch・q10・2,000 フレーム（NaN・∞・巨大な値・非正規化数を含む）
        fuzz_encode_input(10, 12, 6, 2_000, &odd_samples),
        // 22.05 kHz・3 ch・q3・37 フレーム（短い）
        fuzz_encode_input(3, 4, 3, 37, &noise_samples[..90]),
        // メタデータ：範囲の中のループ点と、別名で重複する名前・= を含む値・長い値のタグ
        fuzz_encode_input_meta(
            4,
            7,
            2,
            3_000,
            &FuzzEncodeMeta {
                loop_mode: 1,
                loop_a: 100,
                loop_b: 2_900,
                tags: vec![(1, 4), (9, 2), (13, 3), (14, 12)],
            },
            &sine_samples(300, 0.05),
        ),
        // 範囲の外のループ点（終わりが長さを超える）と、DESCRIPTION・ENCODER・書けない名前・空・NUL の値
        fuzz_encode_input_meta(
            0,
            8,
            1,
            2_000,
            &FuzzEncodeMeta {
                loop_mode: 1,
                loop_a: 1_000,
                loop_b: 2_005,
                tags: vec![(3, 1), (10, 5), (16, 0), (21, 7)],
            },
            &noise_samples,
        ),
        // 逆向きで u64 の端に近いループ点と、小文字の別名・LOOPSTART の名前・ASCII の外の名前・4,096 バイトを超える値
        fuzz_encode_input_meta(
            -1,
            16,
            3,
            1_500,
            &FuzzEncodeMeta {
                loop_mode: 2,
                loop_a: 0,
                loop_b: 10,
                tags: vec![(8, 8), (18, 1), (23, 9), (17, 11)],
            },
            &odd_samples,
        ),
        // 空の音声（0 フレーム）に、終わりが u64 の端のループ点と 4,096 バイトちょうどの値
        fuzz_encode_input_meta(
            10,
            12,
            2,
            0,
            &FuzzEncodeMeta {
                loop_mode: 3,
                loop_a: 0,
                loop_b: 0,
                tags: vec![(0, 10)],
            },
            &[],
        ),
        // copyright と、読み取りが copyright に読む小文字の cprt・大文字の CPRT（別の名前）
        fuzz_encode_input_meta(
            0,
            3,
            1,
            1_000,
            &FuzzEncodeMeta {
                loop_mode: 0,
                loop_a: 0,
                loop_b: 0,
                tags: vec![(6, 1), (28, 2), (29, 3)],
            },
            &noise_samples,
        ),
    ];
    let ogg_sine3 = InputGen::Sine {
        rate: 44_100,
        channels: 3,
        frames: 2_000,
        freq: 440,
        loop_range: None,
    }
    .generate()
    .unwrap();
    let ogg_one = InputGen::AudioNoise {
        rate: 48_000,
        channels: 1,
        frames: 1,
        seed: 9,
    }
    .generate()
    .unwrap();
    let mut audio_doc = Graph::new_single();
    audio_doc
        .push_linear("audio.gain", 1, json!({ "db": -3.5 }), 0)
        .unwrap();
    // M17 段 9：イコライザ（最小位相の M/S を含む 8 段と、直線位相。前にゲインを置いてチェーンにもする）
    let [eq_minimum, eq_linear] = eq_seed_params();
    let mut eq_minimum_doc = Graph::new_single();
    eq_minimum_doc
        .push_linear("audio.eq", 1, eq_minimum, 0)
        .unwrap();
    let mut eq_linear_doc = Graph::new_single();
    eq_linear_doc
        .push_linear("audio.gain", 1, json!({ "db": -1.0 }), 0)
        .unwrap();
    eq_linear_doc
        .push_linear("audio.eq", 1, eq_linear, 0)
        .unwrap();
    // M18 段 6：ダイナミクス（動くバンドのイコライザ → コンプ（オプト・RMS・M/S・サイドチェーン）→ リミッターのチェーンと、
    // ゲイン → パンチの比 ∞）
    let dyn_seeds = dyn_seed_params();
    let mut dyn_chain_doc = Graph::new_single();
    dyn_chain_doc
        .push_linear("audio.eq", 2, dyn_seeds.eq.clone(), 0)
        .unwrap();
    dyn_chain_doc
        .push_linear("audio.compress", 1, dyn_seeds.opto.clone(), 0)
        .unwrap();
    dyn_chain_doc
        .push_linear("audio.limit", 1, dyn_seeds.limit.clone(), 0)
        .unwrap();
    let mut punch_doc = Graph::new_single();
    punch_doc
        .push_linear("audio.gain", 1, json!({ "db": 6.0 }), 0)
        .unwrap();
    punch_doc
        .push_linear("audio.compress", 1, dyn_seeds.punch.clone(), 0)
        .unwrap();
    // M19 段 8：画像の調整・効果・任意角回転・自動補正のチェーン
    let [m19_adjust_doc, m19_filter_rotate_doc, m19_auto_doc] = m19_seed_docs();
    // M20 段 1・段 8：分岐・任意マスク・ダイヤモンド・スキーマ 4 作業色空間・固定素材・0 入力文書
    let [m20_blend_doc, m20_diamond_fixed_doc, m20_zero_input_doc] = m20_seed_docs();
    let [m21_diamond_doc, m21_fill_erase_doc, m21_paint_doc] = m21_seed_docs();
    let [m22_modes_doc, m22_clip_doc, m22_groups_doc] = m22_seed_docs();
    let [m23_soft_grad_doc, m23_retouch_heal_doc] = m23_seed_docs();
    let [m24_transform_warp_doc, m24_liquify_sel_doc] = m24_seed_docs();
    let [m25_text_fx_doc, m25_shape_fx_doc] = m25_seed_docs();
    let m33a_tone_dehaze_doc = m33a_seed_doc();
    let m34a_band_edit_doc = m34a_seed_doc();
    let m34b_loop_crossfade_doc = m34b_seed_doc();
    vec![
        (
            "png",
            vec![
                encoded("png", &noise(PixelFormat::Rgba16), json!({})),
                encoded("png", &noise(PixelFormat::Indexed8), json!({})),
                encoded("png", &with_exif, json!({})),
                encoded("png", &frames, json!({})),
                apng(3, false),
                apng(6, true),
            ],
        ),
        (
            "jpeg",
            vec![
                encoded("jpeg", &with_exif, json!({ "progressive": true })),
                encoded("jpeg", &noise(PixelFormat::Gray8), json!({ "chroma": "420" })),
                fixture("jpeg-422.jpg"),
            ],
        ),
        (
            "gif",
            vec![
                encoded("gif", &frames, json!({})),
                FileGen::Gif {
                    w: 14,
                    h: 9,
                    global_len: 16,
                    repeat: Some(2),
                    frames: vec![gf(0, 0, 14, 9, 0, Some(2), 2, false), gf(3, 2, 20, 9, 8, None, 3, true)],
                    seed: 8,
                }
                .bytes()
                .unwrap(),
            ],
        ),
        (
            "webp",
            vec![
                encoded("webp", &with_exif, json!({})),
                fixture("webp-lossy-alpha.webp"),
                fixture("webp-anim.webp"),
            ],
        ),
        ("aseprite", vec![ase(32), ase(8), ase(16), ase_indexed()]),
        (
            "psd",
            vec![
                psd(psd_base.clone()),
                psd(PsdGen { psb: true, depth: 16, ..psd_base.clone() }),
                psd(PsdGen { mode: 2, compression: 0, transparent_index: Some(1), extra_channels: 0, ..psd_base.clone() }),
                psd(PsdGen { mode: 0, depth: 1, extra_channels: 0, ..psd_base }),
            ],
        ),
        (
            "svg",
            vec![
                br##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="20" height="20"><defs><g id="a"><rect width="3" height="3" fill="#f00"/></g><marker id="m"><circle r="1"/></marker></defs><use xlink:href="#a" x="4"/><path d="M0 0 L5 5 L9 2" stroke="#000" marker-mid="url(#m)"/></svg>"##.to_vec(),
                br#"<?xml version="1.0"?><!DOCTYPE svg [<!ENTITY ns "http://www.w3.org/2000/svg"><!-- c --><!ATTLIST svg x CDATA "1">]><svg xmlns="&ns;" width="4" height="4"><circle cx="2" cy="2" r="1" opacity="0.5"/></svg>"#.to_vec(),
                br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="12" viewBox="0 0 8 6"><defs><linearGradient id="g" x1="0" x2="1"><stop offset="0" stop-color="#f00"/><stop offset="1" stop-color="#00f" stop-opacity="0.3"/></linearGradient><clipPath id="c"><rect width="6" height="4"/></clipPath><pattern id="p" width="2" height="2" patternUnits="userSpaceOnUse"><rect width="1" height="1"/></pattern></defs><g clip-path="url(#c)" transform="rotate(10 4 3)"><rect width="8" height="6" fill="url(#g)"/><ellipse cx="4" cy="3" rx="3" ry="1.5" fill="url(#p)" stroke="#0a0" stroke-width="0.5" stroke-dasharray="1 0.5"/></g><polyline points="0,0 2,5 4,1 7,6" fill="none" stroke="black" style="marker-end:url(#m)"/></svg>"##.to_vec(),
                br##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><style>.a{fill:#123456;opacity:.5}</style><filter id="f"><feGaussianBlur stdDeviation="1"/></filter><mask id="k"><rect width="10" height="5" fill="#fff"/></mask><path class="a" d="M1 1h8v8H1zM3 3l4 4m0-4q-2 3-4 0c1-1 2 2 3 0a2 2 0 1 1 1 1z" mask="url(#k)" filter="url(#f)"/><text x="1" y="9">x</text></svg>"##.to_vec(),
            ],
        ),
        // M11 の検証 S1：フォントを渡した SVG の文字（チャンク・位置・span・代わりのフォント・use・textPath・textLength・拡大）
        (
            "svg_text",
            vec![
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="12" font-family="KuraTest" font-size="6"><text x="0 2 4" y="6">ABCあ<tspan x="1" y="10" font-weight="bold">DEب</tspan>AB</text></svg>"##.as_bytes().to_vec(),
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 12 12" font-family="KuraTest, KuraFallback" font-size="2"><defs><path id="p" d="M1 6 C3 1 9 1 11 6"/><text id="t" y="2" textLength="8">ABAB</text></defs><text><textPath href="#p" startOffset="10%">ABCD<tspan dy="1">E</tspan></textPath></text><use href="#t" transform="scale(2) rotate(10)"/><use href="#t" x="1"/></svg>"##.as_bytes().to_vec(),
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><style>text{font-family:KuraFallback;letter-spacing:1px} .r{direction:rtl}</style><g transform="matrix(1 0 0.5 1 0 0)"><text class="r" y="8" xml:space="preserve">  DE ب A  <tspan y="12">C</tspan></text></g><svg viewBox="0 0 4 4" width="8" height="8"><text y="3" font-size="3">A</text></svg></svg>"##.as_bytes().to_vec(),
            ],
        ),
        (
            "wav",
            vec![
                encoded("wav", &wav_meta, json!({ "bits": 24 })),
                encoded("wav", &wav_meta, json!({ "float": true })),
            ],
        ),
        // 段 6 の音声の読み取り（自作の AIFF・FLAC の書き出しと、他のツールで作ったフィクスチャ）
        (
            "aiff",
            vec![
                encoded("aiff", &wav_meta, json!({ "bits": 24 })),
                encoded("aiff", &wav_meta, json!({ "float": true })),
                fixture("aifc-f32.aif"),
            ],
        ),
        (
            "flac",
            vec![
                encoded("flac", &wav_meta, json!({ "bits": 16 })),
                encoded("flac", &wav_meta, json!({ "bits": 24 })),
                fixture("flac-24.flac"),
            ],
        ),
        (
            "mp3",
            vec![
                fixture("mp3-mpeg2-mono.mp3"),
                fixture("mp3-lame.mp3"),
                fixture("mp3-free.mp3"),
                fixture("mp2-layer2.mp3"),
            ],
        ),
        (
            "ogg",
            vec![
                fixture("ogg-vorbis-loop.ogg"),
                fixture("ogg-opus.ogg"),
                // 自作の書き出し（段 7。短いもの）
                encoded("ogg", &wav_meta, json!({})),
                encoded("ogg", &ogg_sine3, json!({ "quality": 0 })),
                encoded("ogg", &ogg_one, json!({ "quality": 10 })),
            ],
        ),
        ("encode_ogg", encode_ogg),
        (
            "m4a",
            vec![
                fixture("alac-24.m4a"),
                // M16 段 3：自作の MP4 のリーダー（断片・タグ・8 チャンネル）
                fixture("alac-frag.m4a"),
                fixture("alac-tags.m4a"),
                fixture("alac-8ch.m4a"),
                fixture("aac-lc-afconvert.m4a"),
                fixture("aac-lc-ffmpeg.m4a"),
                fixture("aac-he.m4a"),
                // M16 段 4：自作の AAC（モノラル・7.1・PCE の配置）
                fixture("aac-lc-mono.m4a"),
                fixture("aac-lc-8ch-afconvert.m4a"),
                fixture("aac-lc-8ch-pce.m4a"),
            ],
        ),
        (
            "aac",
            vec![
                fixture("aac-lc.aac"),
                // M16 段 4：5.1 の ADTS・途中から SBR の出る ADTS
                fixture("aac-lc-6ch.aac"),
                fixture("aac-lc-then-he.aac"),
            ],
        ),
        (
            "document",
            vec![
                doc.to_canonical_json().unwrap(),
                audio_doc.to_canonical_json().unwrap(),
                paint_doc.to_canonical_json().unwrap(),
                chain_doc.to_canonical_json().unwrap(),
                sprite_doc.to_canonical_json().unwrap(),
                eq_minimum_doc.to_canonical_json().unwrap(),
                eq_linear_doc.to_canonical_json().unwrap(),
                dyn_chain_doc.to_canonical_json().unwrap(),
                punch_doc.to_canonical_json().unwrap(),
                m19_adjust_doc.to_canonical_json().unwrap(),
                m19_filter_rotate_doc.to_canonical_json().unwrap(),
                m19_auto_doc.to_canonical_json().unwrap(),
                m20_blend_doc.to_canonical_json().unwrap(),
                m20_diamond_fixed_doc.to_canonical_json().unwrap(),
                m20_zero_input_doc.to_canonical_json().unwrap(),
                m21_diamond_doc.to_canonical_json().unwrap(),
                m21_fill_erase_doc.to_canonical_json().unwrap(),
                m21_paint_doc.to_canonical_json().unwrap(),
                m22_modes_doc.to_canonical_json().unwrap(),
                m22_clip_doc.to_canonical_json().unwrap(),
                m22_groups_doc.to_canonical_json().unwrap(),
                m23_soft_grad_doc.to_canonical_json().unwrap(),
                m23_retouch_heal_doc.to_canonical_json().unwrap(),
                m24_transform_warp_doc.to_canonical_json().unwrap(),
                m24_liquify_sel_doc.to_canonical_json().unwrap(),
                m25_text_fx_doc.to_canonical_json().unwrap(),
                m25_shape_fx_doc.to_canonical_json().unwrap(),
                m33a_tone_dehaze_doc.to_canonical_json().unwrap(),
                m34a_band_edit_doc.to_canonical_json().unwrap(),
                m34b_loop_crossfade_doc.to_canonical_json().unwrap(),
            ],
        ),
        // M12 の段 2：文書の部品（DB から読み直す外の本文。cargo-fuzz の対象も doc_parts）。文書の JSON と、部品の組
        // （切れ目のある長い描画の文書を分けたもの）
        (
            "doc_parts",
            doc_parts_seeds(&[
                &doc,
                &paint_doc,
                &chain_doc,
                &m19_adjust_doc,
                &m19_filter_rotate_doc,
                &m19_auto_doc,
                &m20_blend_doc,
                &m20_diamond_fixed_doc,
                &m20_zero_input_doc,
                &m21_diamond_doc,
                &m21_fill_erase_doc,
                &m21_paint_doc,
                &m22_modes_doc,
                &m22_clip_doc,
                &m22_groups_doc,
                &m23_soft_grad_doc,
                &m23_retouch_heal_doc,
                &m24_transform_warp_doc,
                &m24_liquify_sel_doc,
                &m25_text_fx_doc,
                &m25_shape_fx_doc,
                &m33a_tone_dehaze_doc,
                &m34a_band_edit_doc,
                &m34b_loop_crossfade_doc,
            ]),
        ),
        // 波形のレベルのバイナリ（kura-peaks。解析 audio.peaks の正規の形。cargo-fuzz の対象は decode_peaks）
        ("peaks", peak_seeds()),
        // M17 段 1：状態の表のバイナリ（kura-state。状態を運ぶ操作が申告する内部用の解析の正規の形。cargo-fuzz の対象も
        // state_table）
        ("state_table", state_table_seeds()),
        // 段 9：アンカー（PNG・APNG・f32 の WAV ＋私用のチャンク。cargo-fuzz の対象は decode_anchor）
        ("anchor", anchor_seeds(&with_exif, &frames, &wav_meta)),
        // M13 段 1：音声のソース（WAV・AIFF・アンカーをチャンクごとにシークして読む。cargo-fuzz の対象も audio_source）
        (
            "audio_source",
            vec![
                encoded("wav", &wav_meta, json!({ "bits": 16 })),
                encoded("wav", &wav_meta, json!({ "float": true })),
                encoded("aiff", &wav_meta, json!({ "bits": 24 })),
                fixture("aifc-f32.aif"),
                fixture("anchor-v1-audio-stereo.wav"),
            ],
        ),
        // M14 段 1：レシピのファイル（cargo-fuzz の対象も recipe）
        ("recipe", recipe_seeds()),
        // M17 段 9：イコライザの引数（cargo-fuzz の対象も eq_args）。操作の例の引数と、上限・端を突くバンドの列
        ("eq_args", kura_test_support::testing::eq_args::eq_args_seeds().unwrap()),
        // M18 段 6：ダイナミクスの引数（cargo-fuzz の対象も dyn_args）。操作の例の引数と、凍結した範囲の端・外を突く記録
        (
            "dyn_args",
            kura_test_support::testing::dyn_args::dyn_args_seeds().unwrap(),
        ),
        // M19 段 8：画像調整・効果・任意角回転・自動補正の全 19 操作の引数（cargo-fuzz の対象も m19_args）
        (
            "m19_args",
            kura_test_support::testing::m19_args::m19_args_seeds().unwrap(),
        ),
        // M20 段 8：空白生成・合成・色空間変換の全 3 操作の引数・形式組・任意マスク・ICC・作業色空間（cargo-fuzz の対象も m20_args）
        (
            "m20_args",
            kura_test_support::testing::m20_args::m20_args_seeds().unwrap(),
        ),
        // M21 段 7：選択範囲とマスクの全 8 操作の引数・形式組・FixedRect/FixedPath/MaskStrokes・角タイル・apply_appended（cargo-fuzz の対象も m21_args）
        (
            "m21_args",
            kura_test_support::testing::m21_args::m21_args_seeds().unwrap(),
        ),
        // M22 段 7：layer.blend v2 全 20 モード×3 composite・Op::migrate(1)・スキーマ 5 NodeMeta・Edit::SetMultiParams（cargo-fuzz の対象も m22_args）
        (
            "m22_args",
            kura_test_support::testing::m22_args::m22_args_seeds().unwrap(),
        ),
        // M22 段 7：PSD/PSB レイヤー読み込み・1 パス一括口・psd-kura-enc/1 往復（cargo-fuzz の対象も psd_layers）
        (
            "psd_layers",
            kura_test_support::testing::psd_layers_fuzz::psd_layers_seeds(),
        ),
        // M23 段 7：paint.actions v2 柔らかいブラシ・グラデーション・修正 6 種・Op::migrate(1)・preview_continue_if（cargo-fuzz の対象も m23_args）
        (
            "m23_args",
            kura_test_support::testing::m23_args::m23_args_seeds().unwrap(),
        ),
        // M24 段 7：image.transform / image.perspective / image.warp / image.liquify・SelectionTransform・SpaceMap::Reset（cargo-fuzz の対象も m24_args）
        (
            "m24_args",
            kura_test_support::testing::m24_args::m24_args_seeds().unwrap(),
        ),
        // M25 段 7：text.render / shape.render / layer.effects・shape_to_vector_path・Dim::AtMost SpaceMap（cargo-fuzz の対象も m25_args）
        (
            "m25_args",
            kura_test_support::testing::m25_args::m25_args_seeds().unwrap(),
        ),
        // M25 段 7：FontCodec（TTF/OTF/TTC/WOFF1/WOFF2/sbix）復号＋skrifa/harfrust/text.render 通過（cargo-fuzz の対象も font_decode）
        (
            "font_decode",
            kura_test_support::testing::font_decode_fuzz::font_decode_seeds(),
        ),
        // M16 段 6：zlib・deflate の展開（cargo-fuzz の対象も inflate）。miniz_oxide の水準ごとの圧縮と、圧縮しない zlib
        (
            "inflate",
            {
                let text: Vec<u8> = (0..4000u32)
                    .map(|i| b"kura inflate seeds "[(i % 19) as usize] ^ ((i / 97) as u8))
                    .collect();
                let mut v: Vec<Vec<u8>> = [0u8, 1, 6, 9]
                    .iter()
                    .flat_map(|&l| {
                        [
                            miniz_oxide::deflate::compress_to_vec_zlib(&text, l),
                            miniz_oxide::deflate::compress_to_vec(&text[..1000], l),
                        ]
                    })
                    .collect();
                v.push(kura_engine::codec::zlib::store_zlib(&text[..300]));
                v
            },
        ),
        // M16 段 7：deflate の圧縮（cargo-fuzz の対象も deflate）。文字・0 の列・繰り返し・雑音
        (
            "deflate",
            vec![
                b"kura deflate seeds kura deflate seeds".to_vec(),
                vec![0u8; 3000],
                (0..5000u32).map(|i| (i % 7) as u8).collect(),
                (0..3000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect(),
                vec![],
            ],
        ),
        // M16 段 8：GIF の LZW（cargo-fuzz の対象も lzw）。先頭の 1 バイトで最小の符号の長さと切れ目を決める
        (
            "lzw",
            vec![
                vec![1, 0x84, 0x8F, 0x59, 0x00],
                vec![7, 0, 1, 2, 3, 4, 5, 6, 7, 0, 1, 2, 3, 3, 3, 3],
                (0..600u32).map(|i| (i * 7 % 13) as u8).collect(),
                vec![0; 1],
            ],
        ),
        // M19 段 6：ICC プロファイル読み取り・分類（cargo-fuzz の対象も icc）
        ("icc", icc_seeds()),
        // M16 段 7：PNG・APNG の書き出し（cargo-fuzz の対象も png_write）。先頭の 8 バイトで形を決め、残りが画素
        (
            "png_write",
            vec![
                vec![3, 40, 20, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8],
                vec![8, 64, 9, 2, 3, 15, 10, 3, 0, 0, 0, 1, 1, 1, 2, 2, 2],
                vec![5, 7, 33, 1, 1, 0, 200, 0, 255, 0, 255, 0],
                vec![0; 8],
            ],
        ),
        // M11：3D モデル（glb の情報・焼き込み・描画。cargo-fuzz の対象も model_glb）
        (
            "model_glb",
            kura_test_support::model_build::sample_glbs()
                .unwrap()
                .into_iter()
                .map(|(_, b)| b)
                // M11 の検証 S3：数と長さを抑えて読む項目（拡張の名前・属性のキー・min・max・uri・generator・材質と
                // プリミティブの extensions）と、確保しない項目（extras・animations）
                .chain([kura_test_support::model_build::glb_bytes(
                    &json!({
                        "asset": { "version": "2.0", "generator": "あ".repeat(100) },
                        "extensionsUsed": ["KHR_materials_unlit", "KHR_draco_mesh_compression", "X"],
                        "extensionsRequired": ["KHR_materials_unlit"],
                        "extras": [[1, 2, { "a": "b" }], "c"],
                        "animations": [{ "channels": [], "samplers": [] }],
                        "scene": 0,
                        "scenes": [{ "nodes": [0, 0, 1] }],
                        "nodes": [{ "mesh": 0, "children": [1] }, { "mesh": 0, "matrix": [1,0,0,0,0,1,0,0,0,0,1,0,0,0,0,1] }],
                        "meshes": [{ "primitives": [{
                            "attributes": { "POSITION": 0, "TEXCOORD_0": 0, "TEXCOORD_01": 0, "_X": 0, "POSITION": 0 },
                            "material": 0,
                            "extensions": { "EXT_meshopt_compression": { "x": [1] } }
                        }] }],
                        "materials": [{ "alphaMode": "MASK", "extensions": { "KHR_materials_unlit": {} } }],
                        "accessors": [{ "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3",
                                        "min": [0, 0, 0, 9, 9], "max": [1, 1, 0] }],
                        "bufferViews": [{ "buffer": 0, "byteLength": 36 }],
                        "buffers": [{ "byteLength": 36, "uri": "data:," }],
                        "images": [{ "uri": "x.png", "mimeType": "image/png" }]
                    }),
                    &[0u8; 36],
                )])
                .collect(),
        ),
    ]
}

/// レシピのシード：素材の格子で切ってコマの時間を付けて並べ直すもの・その各コマに 1px の余白を足すもの（M14 段 1 の設計
/// §1.2 の例そのもの。`image.pad` を含む）・音声の秒のもの・N → 1 の形だけのもの・結び付けのないもの。
fn recipe_seeds() -> Vec<Vec<u8>> {
    use kura_engine::doc::{InputRole, NodeId};
    use kura_engine::recipe::{
        Binding, RangePart, Recipe, RecipeKind, SettingKey, Source, TimeAnchor,
    };
    let chain = |steps: &[(&str, serde_json::Value)]| {
        let mut g = Graph::new_single();
        for (op, p) in steps {
            g.push_linear(op, 1, p.clone(), 0).unwrap();
        }
        g
    };
    let bind = |node: u32, param: &str, part: Option<RangePart>, from: Source| Binding {
        node: NodeId(node),
        param: param.into(),
        part,
        from,
    };
    let time = |ms, anchor| Source::Time { ms, anchor };
    let sheet = Recipe::new(
        "コマを並べ直す".into(),
        "素材の格子で切って並べ直す".into(),
        RecipeKind::Each,
        chain(&[
            (
                "sprite.split_grid",
                json!({ "grid": { "cellW": 4, "cellH": 4, "offsetX": 0, "offsetY": 0, "gapX": 0, "gapY": 0 }, "durationMs": 100, "skipEmpty": false }),
            ),
            ("sprite.pack_grid", json!({ "columns": 8, "gapX": 0, "gapY": 0, "fill": null })),
        ]),
        vec![
            bind(1, "grid", None, Source::Setting { key: SettingKey::Grid }),
            bind(1, "durationMs", None, Source::Setting { key: SettingKey::FrameMs }),
        ],
    )
    .unwrap();
    // 設計 §1.2 の例（格子は 16×16、8 列）
    let padded = Recipe::new(
        "コマに 1px の余白".into(),
        "素材の格子で切って、上下左右に 1px 足して並べ直す".into(),
        RecipeKind::Each,
        chain(&[
            (
                "sprite.split_grid",
                json!({ "grid": { "cellW": 16, "cellH": 16, "offsetX": 0, "offsetY": 0, "gapX": 0, "gapY": 0 }, "durationMs": 100, "skipEmpty": false }),
            ),
            (
                "image.pad",
                json!({ "top": { "px": 1 }, "right": { "px": 1 }, "bottom": { "px": 1 }, "left": { "px": 1 }, "fill": null }),
            ),
            ("sprite.pack_grid", json!({ "columns": 8, "gapX": 0, "gapY": 0, "fill": null })),
        ]),
        vec![
            bind(1, "durationMs", None, Source::Setting { key: SettingKey::FrameMs }),
            bind(1, "grid", None, Source::Setting { key: SettingKey::Grid }),
        ],
    )
    .unwrap();
    let audio = Recipe::new(
        "先頭と終わりを切ってループ".into(),
        String::new(),
        RecipeKind::Each,
        chain(&[
            ("audio.trim", json!({ "start": 0, "end": null })),
            (
                "audio.fade",
                json!({ "fadeIn": 0, "fadeOut": 0, "curve": "linear" }),
            ),
            (
                "audio.set_loop",
                json!({ "loop": { "start": 0, "end": 1 } }),
            ),
        ]),
        vec![
            bind(1, "start", None, time(10, TimeAnchor::Start)),
            bind(1, "end", None, time(5, TimeAnchor::End)),
            bind(2, "fadeIn", None, time(2, TimeAnchor::Start)),
            bind(
                3,
                "loop",
                Some(RangePart::Start),
                time(0, TimeAnchor::Start),
            ),
            bind(3, "loop", Some(RangePart::End), time(0, TimeAnchor::End)),
        ],
    )
    .unwrap();
    let setting = Recipe::new(
        "ループとピボット".into(),
        String::new(),
        RecipeKind::Each,
        chain(&[("audio.set_loop", json!({ "loop": null }))]),
        vec![bind(
            1,
            "loop",
            None,
            Source::Setting {
                key: SettingKey::Loop,
            },
        )],
    )
    .unwrap();
    let mut merge_graph = chain(&[(
        "sprite.pack_grid",
        json!({ "columns": 4, "gapX": 1, "gapY": 1, "fill": null }),
    )]);
    merge_graph.inputs[0].role = InputRole::Selection;
    let merge = Recipe::new(
        "まとめる".into(),
        String::new(),
        RecipeKind::Merge,
        merge_graph,
        Vec::new(),
    )
    .unwrap();
    let plain = Recipe::new(
        "左右".into(),
        String::new(),
        RecipeKind::Each,
        chain(&[
            ("image.flip", json!({ "axis": "horizontal" })),
            ("meta.set_grid", json!({ "grid": null })),
        ]),
        Vec::new(),
    )
    .unwrap();
    // M17 段 9：イコライザ（最小位相の M/S を含む 8 段・直線位相。結び付けはない）
    let [eq_minimum, eq_linear] = eq_seed_params();
    let eq_recipe = Recipe::new(
        "イコライザ".into(),
        String::new(),
        RecipeKind::Each,
        chain(&[("audio.eq", eq_minimum)]),
        Vec::new(),
    )
    .unwrap();
    let eq_linear_recipe = Recipe::new(
        "直線位相のイコライザ".into(),
        String::new(),
        RecipeKind::Each,
        chain(&[
            ("audio.eq", eq_linear),
            ("audio.gain", json!({ "db": -1.0 })),
        ]),
        Vec::new(),
    )
    .unwrap();
    // M18 段 6：ダイナミクス（動くバンドのイコライザ → コンプ → リミッターと、パンチの比 ∞ → リミッター。結び付けはない）
    let dyn_seeds = dyn_seed_params();
    let chain_v = |steps: &[(&str, u16, serde_json::Value)]| {
        let mut g = Graph::new_single();
        for (op, v, p) in steps {
            g.push_linear(op, *v, p.clone(), 0).unwrap();
        }
        g
    };
    let dyn_recipe = Recipe::new(
        "ダイナミクス".into(),
        String::new(),
        RecipeKind::Each,
        chain_v(&[
            ("audio.eq", 2, dyn_seeds.eq.clone()),
            ("audio.compress", 1, dyn_seeds.opto.clone()),
            ("audio.limit", 1, dyn_seeds.limit.clone()),
        ]),
        Vec::new(),
    )
    .unwrap();
    let punch_recipe = Recipe::new(
        "パンチとリミッター".into(),
        String::new(),
        RecipeKind::Each,
        chain_v(&[
            ("audio.compress", 1, dyn_seeds.punch.clone()),
            ("audio.limit", 1, dyn_seeds.limit.clone()),
        ]),
        Vec::new(),
    )
    .unwrap();
    // M19 段 8：画像の調整・効果・任意角回転・自動補正のレシピ
    let [m19_adjust, m19_filter_rotate, m19_auto] = m19_seed_docs();
    let m19_adjust_recipe = Recipe::new(
        "写真の色調".into(),
        "露光・トーン・カーブ・色バランス".into(),
        RecipeKind::Each,
        m19_adjust,
        Vec::new(),
    )
    .unwrap();
    let m19_filter_recipe = Recipe::new(
        "回転とぼかしと粒子".into(),
        "水平補正と効果のチェーン".into(),
        RecipeKind::Each,
        m19_filter_rotate,
        Vec::new(),
    )
    .unwrap();
    let m19_auto_recipe = Recipe::new(
        "自動レベルと自動WB".into(),
        String::new(),
        RecipeKind::Each,
        m19_auto,
        Vec::new(),
    )
    .unwrap();
    // M20 段 8：スキーマ 4 の分岐 DAG（ダイヤモンドのマスク付き調整・layer.blend・color.convert。固定素材なし）
    let m20_branch_recipe = Recipe::new(
        "マスク付きトーンと色変換".into(),
        "分岐のダイヤモンド合成と色空間変換".into(),
        RecipeKind::Each,
        m20_recipe_graph(),
        Vec::new(),
    )
    .unwrap();
    // M21 段 7：色域マスク付き調整ダイヤモンド＋mask.fill＋mask.erase（Origin::Free のみ・異サイズ適用可能）
    let m21_mask_recipe = Recipe::new(
        "色域マスク調整と塗り消し".into(),
        "mask.color_range＋mask.refine＋layer.blend＋mask.fill＋mask.erase".into(),
        RecipeKind::Each,
        m21_recipe_graph(),
        Vec::new(),
    )
    .unwrap();
    // M22 段 7：スキーマ 5 NodeMeta＋layer.blend v2 非通常モード（overlay / color）＋通過グループ（composite=mix）レシピ
    let m22_layer_recipe = Recipe::new(
        "非通常合成と通過グループ".into(),
        "スキーマ 5 NodeMeta・layer.blend v2 overlay/color・composite=mix".into(),
        RecipeKind::Each,
        m22_recipe_graph(),
        Vec::new(),
    )
    .unwrap();
    // M23 段 7：paint.actions v2 グラデーション＋柔らかいブラシ＋修正レシピ
    let m23_brush_recipe = Recipe::new(
        "グラデーションと柔らかいブラシ".into(),
        "paint.actions v2 グラデーション・柔らかいブラシ・ぼかしブラシ".into(),
        RecipeKind::Each,
        m23_recipe_graph(),
        Vec::new(),
    )
    .unwrap();
    // M24 段 7：遠近＋自由変形＋ワープ＋ゆがみ＋選択範囲内変形（外殻 mix）レシピ
    let m24_transform_recipe = Recipe::new(
        "変形と選択範囲内変形".into(),
        "image.perspective・image.transform・image.warp・image.liquify・SelectionTransform".into(),
        RecipeKind::Each,
        m24_recipe_graph(),
        Vec::new(),
    )
    .unwrap();
    // M25 段 7：図形＋3 次ベジェ複合パス＋4 種レイヤー効果レシピ
    let m25_shape_fx_recipe = Recipe::new(
        "図形とレイヤー効果".into(),
        "shape.render（角丸・3 次ベジェ複合パス）＋layer.effects 4 種".into(),
        RecipeKind::Each,
        m25_recipe_graph(),
        Vec::new(),
    )
    .unwrap();
    // M33a：局所トーン＋かすみの除去レシピ
    let m33a_recipe = Recipe::new(
        "局所トーンとかすみ除去".into(),
        "adjust.local_tone ＋ adjust.dehaze".into(),
        RecipeKind::Each,
        m33a_seed_doc(),
        Vec::new(),
    )
    .unwrap();
    // M34a：スペクトログラム帯域編集レシピ
    let m34a_recipe = Recipe::new(
        "帯域編集".into(),
        "audio.band_edit".into(),
        RecipeKind::Each,
        m34a_seed_doc(),
        Vec::new(),
    )
    .unwrap();
    let mut seeds: Vec<Vec<u8>> = [
        sheet,
        padded,
        audio,
        setting,
        merge,
        plain,
        eq_recipe,
        eq_linear_recipe,
        dyn_recipe,
        punch_recipe,
        m19_adjust_recipe,
        m19_filter_recipe,
        m19_auto_recipe,
        m20_branch_recipe,
        m21_mask_recipe,
        m22_layer_recipe,
        m23_brush_recipe,
        m24_transform_recipe,
        m25_shape_fx_recipe,
        m33a_recipe,
        m34a_recipe,
    ]
    .iter()
    .map(|r| r.to_file().unwrap())
    .collect();
    // 引数の整数を 16.0 と書いたもの（読めて、書いて読み直すと同じ。正規の形に往復させずに持つとダミーの crash になった）
    fn floats(v: &mut serde_json::Value) {
        match v {
            serde_json::Value::Number(n) if n.is_u64() || n.is_i64() => {
                let x = n.as_f64().unwrap();
                *v = serde_json::Value::Number(serde_json::Number::from_f64(x).unwrap());
            }
            serde_json::Value::Array(a) => a.iter_mut().for_each(floats),
            serde_json::Value::Object(o) => o.values_mut().for_each(floats),
            _ => {}
        }
    }
    let mut v: serde_json::Value = serde_json::from_slice(&seeds[0]).unwrap();
    for node in v["graph"]["nodes"].as_array_mut().unwrap() {
        floats(&mut node["params"]);
    }
    seeds.push(serde_json::to_vec(&v).unwrap());
    seeds
}

/// レシピのシードはどれも、上限を絞ったファズのエンジンでそのまま読め（読めないシードは変異の元として働かない）、§1.2 の例
/// （image.pad）は素材の設定のある画像に該当する。
#[test]
fn recipe_seeds_load() {
    use std::collections::BTreeMap;

    use kura_engine::doc::InputId;
    use kura_engine::ops::util::GridParam;
    use kura_engine::recipe::Facts;
    use kura_engine::shape::{Dim, Shape};
    let engine =
        kura_engine::render::Engine::with_limits(kura_test_support::testing::fuzz_limits())
            .unwrap();
    let seeds = recipe_seeds();
    let loaded: Vec<_> = seeds
        .iter()
        .map(|s| engine.load_recipe(s).unwrap().recipe)
        .collect();
    // どのシードもファズの対象の確認（書いて読み直すと同じ）を通る
    for (i, s) in seeds.iter().enumerate() {
        kura_test_support::testing::fuzz_recipe(s).unwrap_or_else(|e| panic!("シード {i}：{e}"));
    }
    let padded = loaded
        .iter()
        .find(|r| r.graph.nodes.iter().any(|n| n.op == "image.pad"))
        .unwrap();
    let facts = Facts {
        grid: Some(GridParam {
            cell_w: 4,
            cell_h: 4,
            offset_x: 0,
            offset_y: 0,
            gap_x: 0,
            gap_y: 0,
        }),
        frame_ms: Some(80),
        ..Facts::default()
    };
    let shape = Shape::Image {
        w: Dim::Exact(24),
        h: Dim::Exact(16),
        fmt: PixelFormat::Rgba8,
    };
    let inputs = BTreeMap::from([(InputId(0), shape)]);
    let inst = engine
        .instantiate(&Graph::new_single(), padded, &inputs, &facts)
        .unwrap();
    // 24×16 を 4 で切った 24 コマを 6×6 にして 8 列 → 48×18
    let plan = engine.compile(&inst.graph, &inputs).unwrap();
    assert_eq!(
        plan.output_shapes()[0].1,
        Shape::Image {
            w: Dim::Exact(48),
            h: Dim::Exact(18),
            fmt: PixelFormat::Rgba8
        }
    );
}

/// 文書の部品のシード：文書の JSON と、部品の組（`testing::fuzz_doc_parts_input`）。描画の動作を 150 個に増やした文書は、
/// 切れ目 3 つに分かれる。
fn doc_parts_seeds(docs: &[&Graph]) -> Vec<Vec<u8>> {
    let mut long = docs[1].clone();
    let actions = long.nodes[0].params["actions"].as_array().unwrap().clone();
    long.nodes[0].params["actions"] =
        serde_json::Value::Array(actions.iter().cycle().take(150).cloned().collect());
    let mut seeds = Vec::new();
    for g in docs.iter().copied().chain([&long]) {
        seeds.push(g.to_canonical_json().unwrap());
        seeds.push(kura_test_support::testing::fuzz_doc_parts_input(
            &kura_engine::doc_parts::split(g).unwrap(),
        ));
    }
    seeds
}

/// アンカーのシード：EXIF と ICC 付きの画像・パレットのフレームの列・メタデータ付きの音声。
fn anchor_seeds(image: &Value, frames: &Value, audio: &Value) -> Vec<Vec<u8>> {
    use kura_engine::codec::anchor::{AnchorContext, write_verified};
    [image, frames, audio]
        .into_iter()
        .map(|v| {
            let stamp = kura_engine::codec::DecodeStamp {
                codec: "fake-platform-dec/1".into(),
                tier: kura_engine::codec::Tier::Platform,
                reproducible: false,
                value_digest: v.digest().unwrap(),
                env: Some(kura_test_support::testing::FakePlatformDecoder::default_env()),
            };
            write_verified(
                v,
                &stamp,
                &AnchorContext::default(),
                &kura_engine::Limits::default(),
                &NoMonitor,
            )
            .unwrap()
            .0
        })
        .collect()
}

/// 状態の表のシード：試験の操作（`test.iir1`）の表の解析の例（先読み・リンク・格子の違い・NaN のフラグ）の正規の形と、イコライザの表
/// （`audio.eq_state`。M17 段 9：M/S を含む 8 段のステレオ・同じバンドのモノラル・格子をまたぐ長さ・NaN のフラグ）、
/// ダイナミクスの表（M18 段 6：`audio.compress_state` のオプト・M/S・サイドチェーンとパンチ・比 ∞、`audio.limit_state`、
/// `audio.eq_dynamic_state` を同じ 4 つの入力と 3 チャンネルに）。
fn state_table_seeds() -> Vec<Vec<u8>> {
    use kura_engine::analysis::audio::compress_state::{CompressState, CompressStateParams};
    use kura_engine::analysis::audio::eq_dynamic_state::{EqDynamicState, EqDynamicStateParams};
    use kura_engine::analysis::audio::eq_state::{EqState, EqStateParams};
    use kura_engine::analysis::audio::limit_state::{LimitState, LimitStateParams};
    use kura_engine::analysis::{Analysis, AnalysisOutput, AnalyzeCx};
    use kura_engine::ops::audio::compress::CompressParams;
    use kura_engine::ops::audio::eq::EqParams;
    use kura_engine::ops::audio::limit::LimitParams;
    use kura_engine::testgen::NonFiniteSample;
    use kura_test_support::testing::stateful::Iir1State;
    let limits = kura_engine::Limits::default();
    let cx = AnalyzeCx {
        mon: &NoMonitor,
        limits: &limits,
    };
    let mut seeds: Vec<Vec<u8>> = Iir1State::examples()
        .into_iter()
        .filter(|e| {
            e.input
                .generate()
                .is_ok_and(|v| v.shape().value_bytes() < 1 << 20)
        })
        .map(|e| {
            let v = e.input.generate().unwrap();
            Iir1State::run(&e.params, &v, &cx)
                .unwrap()
                .to_canonical()
                .unwrap()
        })
        .collect();
    let [minimum, _] = eq_seed_params();
    let p = EqStateParams::of(&serde_json::from_value::<EqParams>(minimum).unwrap());
    let noise = |channels, frames| InputGen::AudioNoise {
        rate: 48_000,
        channels,
        frames,
        seed: 17,
    };
    let inputs: Vec<Value> = [
        noise(2, 3_000),
        noise(1, 3_000),
        noise(2, 65_536 + 700),
        InputGen::NonFinite {
            base: Box::new(noise(2, 2_000)),
            at: vec![
                (1, 300, NonFiniteSample::Nan),
                (0, 1_999, NonFiniteSample::Inf),
            ],
        },
    ]
    .into_iter()
    .map(|i| i.generate().unwrap())
    .collect();
    for v in &inputs {
        seeds.push(EqState::run(&p, v, &cx).unwrap().to_canonical().unwrap());
    }
    // M18 段 6：ダイナミクスの表（同じ入力と 3 チャンネル）
    let d = dyn_seed_params();
    let three = noise(3, 2_500).generate().unwrap();
    let opto = CompressStateParams::of(&serde_json::from_value::<CompressParams>(d.opto).unwrap());
    let punch =
        CompressStateParams::of(&serde_json::from_value::<CompressParams>(d.punch).unwrap());
    let limit = LimitStateParams::of(&serde_json::from_value::<LimitParams>(d.limit).unwrap());
    let moving = EqDynamicStateParams::of(&serde_json::from_value::<EqParams>(d.eq).unwrap());
    for v in inputs.iter().chain([&three]) {
        for t in [
            CompressState::run(&opto, v, &cx).unwrap().to_canonical(),
            CompressState::run(&punch, v, &cx).unwrap().to_canonical(),
            LimitState::run(&limit, v, &cx).unwrap().to_canonical(),
            EqDynamicState::run(&moving, v, &cx).unwrap().to_canonical(),
        ] {
            seeds.push(t.unwrap());
        }
    }
    seeds
}

/// ダイナミクスのシードの引数（M18 段 6）。
struct DynSeeds {
    /// コンプ：オプト・RMS・M/S・サイドチェーン（ローカットとベル）・先読み・hold・mix・出力の利得。
    opto: serde_json::Value,
    /// コンプ：パンチ・比 ∞・ニーなし・range 12・独立。
    punch: serde_json::Value,
    /// リミッター：−1 dBTP・入力の利得 6 dB・先読み 1.5 ms・release 50 ms・リンク。
    limit: serde_json::Value,
    /// イコライザ（`audio.eq` v2）：下げるベル・S を上げるハイシェルフ・幅 0 のローシェルフ（動かない）の動くバンドとカット。
    eq: serde_json::Value,
}

fn dyn_seed_params() -> DynSeeds {
    DynSeeds {
        opto: json!({
            "style": "opto", "detection": "rms", "thresholdDb": -24, "ratio": 3, "kneeDb": 6,
            "rangeDb": 30, "attackMs": 5, "releaseMs": 200, "holdMs": 2, "lookaheadMs": 1.5,
            "link": 100, "midSide": true,
            "sidechain": [
                { "type": "lowCut", "freq": 120, "slope": 12 },
                { "type": "bell", "freq": 3000, "gainDb": 4, "q": 1.2 }
            ],
            "mix": 80, "gainDb": 2
        }),
        punch: json!({
            "style": "punch", "thresholdDb": -12, "ratio": "inf", "kneeDb": 0, "rangeDb": 12,
            "attackMs": 0.005, "releaseMs": 50, "link": 0
        }),
        limit: json!({
            "ceilingDb": -1, "inputGainDb": 6, "lookaheadMs": 1.5, "releaseMs": 50, "link": 100
        }),
        eq: json!({
            "bands": [
                { "type": "bell", "freq": 1000, "gainDb": 2, "q": 1.5,
                  "dynamic": { "thresholdDb": -30, "rangeDb": -6, "attackMs": 5, "releaseMs": 100, "ratio": 4 } },
                { "type": "highShelf", "freq": 6000, "q": 0.7, "channel": "side",
                  "dynamic": { "thresholdDb": -40, "rangeDb": 4, "ratio": 2 } },
                { "type": "lowCut", "freq": 40, "slope": 12 },
                { "type": "lowShelf", "freq": 120, "gainDb": 3, "q": 0.7, "dynamic": { "rangeDb": 0 } }
            ],
            "phase": "minimum",
            "gainDb": -1
        }),
    }
}

/// イコライザのシードの引数（M17 段 9）：最小位相（M/S・L・R を含む 8 段。カットは 1 段の傾き）と直線位相（M のバンドを含む。
/// FIR は 2^13 + 1 タップ）。
fn eq_seed_params() -> [serde_json::Value; 2] {
    let minimum = json!({
        "bands": [
            { "type": "lowShelf", "freq": 120, "gainDb": 4.5, "q": 0.7 },
            { "type": "bell", "freq": 900, "gainDb": -6, "q": 2.5, "channel": "mid" },
            { "type": "bell", "freq": 3000, "gainDb": 3, "q": 1.2, "channel": "side" },
            { "type": "highShelf", "freq": 9000, "gainDb": -3, "q": 1 },
            { "type": "lowCut", "freq": 40, "slope": 12 },
            { "type": "highCut", "freq": 15000, "slope": 6, "channel": "left" },
            { "type": "notch", "freq": 60, "q": 8, "channel": "right" },
            { "type": "tilt", "freq": 1000, "gainDb": 2 },
            { "type": "bell", "freq": 5000, "gainDb": 6, "enabled": false }
        ],
        "phase": "minimum",
        "gainDb": -1.5
    });
    let linear = json!({
        "bands": [
            { "type": "bell", "freq": 1000, "gainDb": 4, "q": 1 },
            { "type": "highShelf", "freq": 8000, "gainDb": -3, "q": 0.7 },
            { "type": "lowCut", "freq": 80, "slope": 12 },
            { "type": "bell", "freq": 400, "gainDb": 3, "q": 0.8, "channel": "mid" }
        ],
        "phase": "linear",
        "gainDb": 1
    });
    [minimum, linear]
}

/// 波形のレベルのバイナリのシード：5 レベル・一部のレベル・1 レベル・長さ 0。
fn peak_seeds() -> Vec<Vec<u8>> {
    let engine = kura_engine::Engine::new().unwrap();
    let audio = |frames, channels| {
        InputGen::AudioNoise {
            rate: 22_050,
            channels,
            frames,
            seed: 5,
        }
        .generate()
        .unwrap()
    };
    [
        (audio(70_001, 2), json!({})),
        (
            audio(9_000, 1),
            json!({ "finest": 4_096, "coarsest": 16_384 }),
        ),
        (audio(300, 3), json!({ "finest": 1_024, "coarsest": 1_024 })),
        (audio(0, 1), json!({})),
    ]
    .into_iter()
    .map(|(v, params)| {
        engine
            .analyze_dyn(
                &kura_engine::analysis::AnalysisRequest {
                    id: "audio.peaks".into(),
                    v: None,
                    params,
                },
                &v,
                &NoMonitor,
            )
            .unwrap()
            .output
    })
    .collect()
}

const INTERESTING: [u32; 8] = [
    0,
    1,
    0x7F,
    0xFF,
    0xFFFF,
    0x7FFF_FFFF,
    0x8000_0000,
    0xFFFF_FFFF,
];

/// 1 回の変異。
fn mutate(r: &mut ChaCha8Rng, seeds: &[Vec<u8>]) -> Vec<u8> {
    let mut b = seeds[r.next_u32() as usize % seeds.len()].clone();
    for _ in 0..1 + r.next_u32() % 6 {
        if b.is_empty() {
            b.push(0);
        }
        let len = b.len();
        let at = r.next_u32() as usize % len;
        match r.next_u32() % 8 {
            0 => b[at] ^= 1 << (r.next_u32() % 8),
            1 => b[at] = r.next_u32() as u8,
            2 => {
                let v = INTERESTING[r.next_u32() as usize % INTERESTING.len()];
                let bytes = if r.next_u32().is_multiple_of(2) {
                    v.to_be_bytes()
                } else {
                    v.to_le_bytes()
                };
                for (k, x) in bytes.iter().enumerate() {
                    if let Some(c) = b.get_mut(at + k) {
                        *c = *x;
                    }
                }
            }
            3 => {
                let n = 1 + r.next_u32() as usize % 16;
                let ins: Vec<u8> = (0..n).map(|_| r.next_u32() as u8).collect();
                b.splice(at..at, ins);
            }
            4 => {
                let n = (1 + r.next_u32() as usize % 32).min(len - at);
                b.drain(at..at + n);
            }
            5 => {
                let n = (1 + r.next_u32() as usize % 64).min(len - at);
                let copy = b[at..at + n].to_vec();
                let to = r.next_u32() as usize % b.len();
                b.splice(to..to, copy);
            }
            6 => {
                let other = &seeds[r.next_u32() as usize % seeds.len()];
                if !other.is_empty() {
                    let from = r.next_u32() as usize % other.len();
                    let n = (1 + r.next_u32() as usize % 128).min(other.len() - from);
                    let end = (at + n).min(b.len());
                    b.splice(at..end, other[from..from + n].iter().copied());
                }
            }
            _ => b.truncate(at.max(1)),
        }
    }
    b
}

fn run(target: &str, input: &[u8]) -> Result<(), String> {
    if target == "document" {
        fuzz_document(input)
    } else if target == "doc_parts" {
        fuzz_doc_parts(input)
    } else if target == "peaks" {
        fuzz_peaks(input)
    } else if target == "state_table" {
        fuzz_state_table(input)
    } else if target == "audio_source" {
        fuzz_audio_source(input)
    } else if target == "model_glb" {
        fuzz_model(input)
    } else if target == "recipe" {
        fuzz_recipe(input)
    } else if target == "eq_args" {
        fuzz_eq_args(input)
    } else if target == "dyn_args" {
        fuzz_dyn_args(input)
    } else if target == "m19_args" {
        fuzz_m19_args(input)
    } else if target == "m20_args" {
        fuzz_m20_args(input)
    } else if target == "m21_args" {
        fuzz_m21_args(input)
    } else if target == "m22_args" {
        fuzz_m22_args(input)
    } else if target == "psd_layers" {
        fuzz_psd_layers(input)
    } else if target == "m23_args" {
        fuzz_m23_args(input)
    } else if target == "m24_args" {
        fuzz_m24_args(input)
    } else if target == "m25_args" {
        fuzz_m25_args(input)
    } else if target == "font_decode" {
        fuzz_font_decode(input)
    } else if target == "inflate" {
        fuzz_inflate(input)
    } else if target == "deflate" {
        fuzz_deflate(input)
    } else if target == "png_write" {
        fuzz_png_write(input)
    } else if target == "lzw" {
        fuzz_lzw(input)
    } else if target == "icc" {
        fuzz_icc(input)
    } else if target == "svg_text" {
        fuzz_svg_text(input)
    } else if let Some(format) = target.strip_prefix("encode_") {
        fuzz_encode(format, input)
    } else {
        fuzz_decode(target, input)
    }
}

fn found_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/fuzz-smoke")
}

/// 対象ごとに `budget`（回数か秒数）だけ回し、見つけたものを返す。1 つの対象で 5 件見つけたら、次の対象へ移る。
/// `KURA_FUZZ_ONLY`（`svg,wav` のようにカンマで区切る）があれば、その対象だけを回す。
fn fuzz(budget: impl Fn(u64, f64) -> bool) -> Vec<String> {
    let mut found = Vec::new();
    let dir = found_dir();
    #[allow(clippy::disallowed_methods)]
    let only = std::env::var("KURA_FUZZ_ONLY").ok();
    for (k, (target, seeds)) in targets().into_iter().enumerate() {
        if only
            .as_ref()
            .is_some_and(|o| !o.split(',').any(|t| t == target))
        {
            continue;
        }
        let mut here = 0;
        // 種そのものは通る
        for s in &seeds {
            if let Err(e) = run(target, s) {
                found.push(format!("{target}: シードで {e}"));
            }
        }
        let mut r = kura_engine::determinism::rng(0xF022 + k as u64);
        #[allow(clippy::disallowed_methods)]
        let start = std::time::Instant::now();
        let mut n = 0u64;
        #[allow(clippy::disallowed_methods)]
        while budget(n, start.elapsed().as_secs_f64()) {
            let input = mutate(&mut r, &seeds);
            if let Err(e) = run(target, &input) {
                std::fs::create_dir_all(&dir).unwrap();
                let path = dir.join(format!("{target}-{n}.bin"));
                std::fs::write(&path, &input).unwrap();
                found.push(format!("{target}: {e}（{}）", path.display()));
                here += 1;
                if here >= 5 {
                    break;
                }
            }
            n += 1;
        }
        eprintln!("{target}: {n} 回");
    }
    found
}

/// ふだんのテスト：対象ごとに 150 回。
#[test]
fn quick() {
    let found = fuzz(|n, _| n < 150);
    assert!(found.is_empty(), "\n{}", found.join("\n"));
}

/// 長く回す：`KURA_FUZZ_SECS` 秒（既定 30）ずつ。
#[test]
#[ignore]
fn long() {
    #[allow(clippy::disallowed_methods)]
    let secs: f64 = std::env::var("KURA_FUZZ_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(30.0);
    let found = fuzz(|_, t| t < secs);
    assert!(found.is_empty(), "\n{}", found.join("\n"));
}

/// シードを cargo-fuzz のシードのストア（`fuzz/corpus/<対象>/`。git には入れない）に書き出す（fuzz/README.md）。
/// 対象の名前は、デコーダは `decode_<形式>`、自前のエンコーダは `encode_<形式>`、文書は `document`、文書の部品は `doc_parts`、3D モデルは `model_glb`、
/// レシピは `recipe`、状態の表は `state_table`、イコライザの引数は `eq_args`、ダイナミクスの引数は `dyn_args`、ICC は `icc`、
/// M19 の画像の調整・効果・任意角度回転・自動補正の引数は `m19_args`、M20 の空白生成・合成・色変換の引数は `m20_args`、
/// M21 の選択範囲とマスクの引数は `m21_args`、M22 のレイヤー合成・メタデータ・一括更新の引数は `m22_args`、
/// PSD レイヤー読み書きは `psd_layers`、M23 のブラシと修正の引数は `m23_args`、M24 の変形の引数は `m24_args`、
/// M25 の文字・図形・レイヤー効果の引数は `m25_args`、フォント復号は `font_decode`（ほかの名前は `fuzz/fuzz_targets/` と同じ）。
#[test]
#[ignore]
fn export_seeds() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/corpus");
    let mut n = 0;
    for (target, seeds) in targets() {
        let name = if target == "document"
            || target == "doc_parts"
            || target == "model_glb"
            || target == "audio_source"
            || target == "recipe"
            || target == "state_table"
            || target == "eq_args"
            || target == "dyn_args"
            || target == "m19_args"
            || target == "m20_args"
            || target == "m21_args"
            || target == "m22_args"
            || target == "psd_layers"
            || target == "m23_args"
            || target == "m24_args"
            || target == "m25_args"
            || target == "font_decode"
            || target == "inflate"
            || target == "deflate"
            || target == "png_write"
            || target == "lzw"
            || target == "icc"
            || target.starts_with("encode_")
        {
            target.to_string()
        } else {
            format!("decode_{target}")
        };
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        for (i, s) in seeds.iter().enumerate() {
            std::fs::write(dir.join(format!("seed-{i:03}")), s).unwrap();
            n += 1;
        }
    }
    // 登録されたすべての操作の例を、1 ノードの文書にしてシードにする（引数の形の種類が多い）
    let engine = kura_engine::Engine::new().unwrap();
    let dir = root.join("document");
    for op in engine.registry().all() {
        for ex in op.examples().unwrap() {
            let g = kura_test_support::testing::multi_node_graph(
                op.id(),
                op.version(),
                ex.params.clone(),
                ex.inputs.len(),
            )
            .unwrap();
            let file = format!("op-{}-v{}-{}", op.id(), op.version(), ex.name);
            std::fs::write(dir.join(file), g.to_canonical_json().unwrap()).unwrap();
            n += 1;
        }
    }
    // デコーダのゴールデンに凍結した作り方（`FileGen`）のファイルもシードにする（形の種類が多い）
    let goldens = kura_engine_tests::engine_root().join("goldens-codecs");
    for entry in std::fs::read_dir(&goldens).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if !name.contains("-dec@") {
            continue;
        }
        for (i, line) in std::fs::read_to_string(&path).unwrap().lines().enumerate() {
            let v: serde_json::Value = serde_json::from_str(line).unwrap();
            let file: FileGen = serde_json::from_value(v["source"].clone()).unwrap();
            let Ok(bytes) = file.bytes() else { continue };
            let dir = root.join(format!("decode_{}", file.format()));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join(format!("golden-{}-{i:03}", name.trim_end_matches(".jsonl"))),
                bytes,
            )
            .unwrap();
            n += 1;
        }
    }
    eprintln!("{n} 個のシードを {} に書きました", root.display());
}

/// 見つけた入力（`target/fuzz-smoke/<対象>-<回>.bin`）を読み直して流す。修正したあとに確認する。
#[test]
#[ignore]
fn replay() {
    let Ok(dir) = std::fs::read_dir(found_dir()) else {
        return;
    };
    let mut found = Vec::new();
    let mut n = 0;
    for entry in dir {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let Some((target, _)) = name.split_once('-') else {
            continue;
        };
        n += 1;
        if let Err(e) = run(target, &std::fs::read(&path).unwrap()) {
            found.push(format!("{name}: {e}"));
        }
    }
    eprintln!("{n} 件を流しました");
    assert!(found.is_empty(), "\n{}", found.join("\n"));
}

/// シードが、デコーダの主な経路に届く（カバレッジで見つけた穴：aseprite のパレットの番号のまま描く経路には、どのシードも届いていなかった）。
#[test]
fn seeds_reach_indexed_aseprite() {
    let (_, seeds) = targets()
        .into_iter()
        .find(|(f, _)| *f == "aseprite")
        .unwrap();
    let indexed = seeds.iter().any(|b| {
        let v = CodecSet::pinned().decode(
            &mut std::io::Cursor::new(b.clone()),
            "aseprite",
            &Default::default(),
            &Default::default(),
            &NoMonitor,
        );
        match v {
            Ok((Value::Frames(f), _)) => f
                .frames()
                .iter()
                .all(|x| x.px.format() == PixelFormat::Indexed8),
            Ok((Value::Image(i), _)) => i.px.format() == PixelFormat::Indexed8,
            _ => false,
        }
    });
    assert!(indexed);
}

/// イコライザの引数のシード（M17 段 9）が、拒否する・段のない・最小位相・動くバンド（M18 段 4）・直線位相のどれにも届き、どれも確認を通る。
#[test]
fn eq_args_seeds_reach_every_path() {
    use kura_test_support::testing::eq_args::{EqOutcome, eq_args_case, eq_args_seeds};
    let mut seen = Vec::new();
    for (i, s) in eq_args_seeds().unwrap().iter().enumerate() {
        let got = eq_args_case(s, None).unwrap_or_else(|e| panic!("シード {i}：{e}"));
        eprintln!("シード {i}：{got:?}");
        seen.push(got);
    }
    for want in [
        EqOutcome::Refused,
        EqOutcome::Plain,
        EqOutcome::Minimum,
        EqOutcome::Dynamic,
        EqOutcome::Linear,
    ] {
        assert!(seen.contains(&want), "{want:?} に届くシードがありません");
    }
}

/// `dyn_args` の凍結した範囲の判定（`out_of_frozen_range`）が、範囲の外の数・型の違い・未知の項目・未知の綴り・凍結した
/// 契約に入れない項目・バンドの列の外を見分け、操作の例（範囲の中）は外と言わない（M18 段 6）。
#[test]
fn dyn_args_frozen_range_sees_each_kind() {
    use kura_test_support::testing::dyn_args::{DynOp, out_of_frozen_range};
    let bad = |op: DynOp, v: serde_json::Value| {
        assert!(
            out_of_frozen_range(op, &v).is_some(),
            "{} を外と言いません：{v}",
            op.id()
        );
    };
    let good = |op: DynOp, v: serde_json::Value| {
        assert_eq!(out_of_frozen_range(op, &v), None, "{}：{v}", op.id());
    };
    let c = DynOp::Compress;
    good(
        c,
        json!({ "style": "opto", "detection": "rms", "ratio": "inf", "midSide": true, "sidechain": [] }),
    );
    bad(c, json!({ "ratio": "INF" }));
    bad(c, json!({ "ratio": 0.5 }));
    bad(c, json!({ "kneeDb": 72.000_000_1 }));
    bad(c, json!({ "style": "fast" }));
    bad(c, json!({ "detection": "avg" }));
    bad(c, json!({ "midSide": 1 }));
    bad(c, json!({ "sidechain": null }));
    bad(c, json!({ "x": 1 }));
    bad(
        c,
        json!({ "sidechain": [{ "type": "bell", "freq": 1000.0, "dynamic": null }] }),
    );
    bad(
        c,
        json!({ "sidechain": [{ "type": "lowCut", "freq": 5.0 }] }),
    );
    bad(
        c,
        json!({ "sidechain": [{ "type": "lowShelf", "freq": 100.0, "q": 4.5 }] }),
    );
    bad(
        c,
        json!({ "sidechain": [{ "type": "lowCut", "freq": 100.0, "slope": 30 }] }),
    );
    let l = DynOp::Limit;
    good(l, json!({ "ceilingDb": -1.0, "inputGainDb": 24.0 }));
    bad(l, json!({ "mix": 50 }));
    bad(l, json!({ "inputGainDb": 24.5 }));
    bad(l, json!({ "releaseMs": "50" }));
    let e = DynOp::Eq;
    good(
        e,
        json!({ "bands": [{ "type": "bell", "freq": 1000.0, "dynamic": { "rangeDb": -6.0 } }] }),
    );
    good(
        e,
        json!({ "phase": "linear", "bands": [{ "type": "bell", "freq": 1000.0, "dynamic": { "rangeDb": 0.0 } }] }),
    );
    bad(
        e,
        json!({ "phase": "linear", "bands": [{ "type": "bell", "freq": 1000.0, "dynamic": {} }] }),
    );
    bad(e, json!({ "phase": "both", "bands": [] }));
    bad(
        e,
        json!({ "bands": [{ "type": "notch", "freq": 1000.0, "dynamic": { "rangeDb": -6.0 } }] }),
    );
    bad(
        e,
        json!({ "bands": [{ "type": "bell", "freq": 1000.0, "dynamic": { "rangeDb": -6.0, "x": 1 } }] }),
    );
    bad(
        e,
        json!({ "bands": [{ "type": "bell", "freq": 1000.0, "dynamic": { "attackMs": 0.05 } }] }),
    );
    bad(
        e,
        json!({ "bands": [{ "type": "bell", "freq": 1000.0, "channel": "center" }] }),
    );
    let cuts: Vec<serde_json::Value> = (0..7)
        .map(|_| json!({ "type": "lowCut", "freq": 100.0, "slope": 96 }))
        .collect();
    bad(e, json!({ "bands": cuts }));
    // 例はどれも範囲の中
    let engine = kura_engine::Engine::new().unwrap();
    let mut n = 0;
    for reg in engine.registry().all() {
        let op = match (reg.id(), reg.version()) {
            ("audio.compress", 1) => DynOp::Compress,
            ("audio.limit", 1) => DynOp::Limit,
            ("audio.eq", 2) => DynOp::Eq,
            _ => continue,
        };
        for ex in reg.examples().unwrap() {
            good(op, ex.params.clone());
            n += 1;
        }
    }
    assert!(n > 20, "例が {n} 個");
}

/// ダイナミクスの引数のシード（M18 段 6）が、拒否する・状態の表を使わない・コンプ・リミッター・動くバンドのない最小位相・動くバンド・
/// 直線位相のどれにも届き、どれも確認を通る。
#[test]
fn dyn_args_seeds_reach_every_path() {
    use kura_test_support::testing::dyn_args::{DynOutcome, dyn_args_case, dyn_args_seeds};
    let mut seen = Vec::new();
    for (i, s) in dyn_args_seeds().unwrap().iter().enumerate() {
        let got = dyn_args_case(s, None).unwrap_or_else(|e| panic!("シード {i}：{e}"));
        seen.push(got);
    }
    for want in [
        DynOutcome::Refused,
        DynOutcome::Plain,
        DynOutcome::Compress,
        DynOutcome::Limit,
        DynOutcome::EqStatic,
        DynOutcome::EqDynamic,
        DynOutcome::EqLinear,
    ] {
        let n = seen.iter().filter(|o| **o == want).count();
        eprintln!("{want:?}：{n} 個");
        assert!(n > 0, "{want:?} に届くシードがありません");
    }
}

/// document・recipe・state_table のシードのダイナミクス（M18 段 6）が、それぞれの対象の確認を通る（読めないシードは変異の元として
/// 働かない）。
#[test]
fn dynamics_seeds_pass_their_targets() {
    let all = targets();
    let get = |name: &str| {
        all.iter()
            .find(|(t, _)| *t == name)
            .map(|(_, s)| s.clone())
            .unwrap()
    };
    // 文書とレシピは、コンプを含むシード（チェーンと punch）を内容で選ぶ（並びに頼らない）
    let dynamics = |seeds: Vec<Vec<u8>>| -> Vec<Vec<u8>> {
        seeds
            .into_iter()
            .filter(|s| String::from_utf8_lossy(s).contains("audio.compress"))
            .collect()
    };
    let docs = dynamics(get("document"));
    assert_eq!(docs.len(), 2);
    for s in &docs {
        fuzz_document(s).unwrap();
    }
    let recipes = dynamics(recipe_seeds());
    assert_eq!(recipes.len(), 2);
    for s in &recipes {
        fuzz_recipe(s).unwrap();
    }
    for s in get("state_table") {
        fuzz_state_table(&s).unwrap();
    }
}

/// M19 の文書・レシピシード（調整 9 操作のチェーン・回転＋効果 4＋特殊調整 3 のチェーン・自動補正 2 のチェーン）。
fn m19_seed_docs() -> [Graph; 3] {
    let mut adjust = Graph::new_single();
    for (op, p) in [
        ("adjust.exposure", json!({ "ev": 0.4 })),
        (
            "adjust.tone",
            json!({ "brightness": 5, "contrast": 12, "highlights": -15, "shadows": 20, "whites": 4, "blacks": -6 }),
        ),
        (
            "adjust.levels",
            json!({ "master": { "inBlack": 0.02, "inWhite": 0.96, "gamma": 1.1, "outBlack": 0.0, "outWhite": 1.0 } }),
        ),
        (
            "adjust.curves",
            json!({ "master": [[0.0, 0.0], [0.25, 0.22], [0.75, 0.79], [1.0, 1.0]] }),
        ),
        (
            "adjust.hsl",
            json!({ "mode": "adjust", "hue": 8, "saturation": 10, "lightness": 2 }),
        ),
        (
            "adjust.vibrance",
            json!({ "vibrance": 18, "saturation": 4 }),
        ),
        (
            "adjust.white_balance",
            json!({ "temperature": 12, "tint": -4 }),
        ),
        (
            "adjust.color_balance",
            json!({ "midtonesCyanRed": 6, "highlightsYellowBlue": -8, "preserveLuminosity": true }),
        ),
        (
            "adjust.channel_mixer",
            json!({ "mode": "color", "red": { "r": 102, "g": -2, "b": 0, "constant": 0 } }),
        ),
    ] {
        adjust.push_linear(op, 1, p, 0).unwrap();
    }

    let mut filter_rot = Graph::new_single();
    for (op, p, seed) in [
        (
            "image.rotate",
            json!({ "angle": 12.5, "canvas": "crop", "filter": "lanczos3" }),
            0u64,
        ),
        ("filter.gaussian_blur", json!({ "radius": 2.0 }), 0),
        (
            "filter.unsharp_mask",
            json!({ "amount": 80, "radius": 1.5, "threshold": 4 }),
            0,
        ),
        (
            "filter.vignette",
            json!({ "amount": -25, "midpoint": 50, "roundness": 0, "feather": 50 }),
            0,
        ),
        (
            "filter.noise",
            json!({ "amount": 10, "monochrome": false }),
            19,
        ),
        ("adjust.posterize", json!({ "levels": 12 }), 0),
        ("adjust.threshold", json!({ "level": 120 }), 0),
        ("adjust.invert", json!({}), 0),
    ] {
        filter_rot.push_linear(op, 1, p, seed).unwrap();
    }

    let mut auto_doc = Graph::new_single();
    for (op, p) in [
        (
            "adjust.auto_levels",
            json!({ "clip": 0.5, "perChannel": false }),
        ),
        ("adjust.auto_white_balance", json!({ "amount": 80 })),
        ("adjust.tone", json!({ "contrast": 10 })),
    ] {
        auto_doc.push_linear(op, 1, p, 0).unwrap();
    }

    [adjust, filter_rot, auto_doc]
}

/// `m19_args` の凍結した範囲の判定（`out_of_frozen_range`）が、範囲の外・型の違い・未知の項目を見分け、
/// 全 19 操作の登録済み例はどれも範囲の中と判定する（M19 段 8）。
#[test]
fn m19_args_frozen_range_sees_each_kind() {
    use kura_test_support::testing::m19_args::{M19Op, out_of_frozen_range};
    let bad = |op: M19Op, v: serde_json::Value| {
        assert!(
            out_of_frozen_range(op, &v, 128).is_some(),
            "{} を外と言いません：{v}",
            op.id()
        );
    };
    let good = |op: M19Op, v: serde_json::Value| {
        assert_eq!(out_of_frozen_range(op, &v, 128), None, "{}：{v}", op.id());
    };
    bad(M19Op::Exposure, json!({ "ev": 5.5 }));
    bad(M19Op::Exposure, json!({ "x": 1 }));
    bad(M19Op::Tone, json!({ "brightness": -101 }));
    bad(
        M19Op::Levels,
        json!({ "master": { "inBlack": 0.5, "inWhite": 0.5 } }),
    );
    bad(M19Op::Levels, json!({ "master": { "gamma": 0.05 } }));
    bad(
        M19Op::Curves,
        json!({ "master": [[0.0, 0.0], [0.5, 0.5], [0.5, 0.6]] }),
    );
    bad(M19Op::Curves, json!({ "master": [[0.0, 0.0]] }));
    bad(M19Op::Hsl, json!({ "mode": "sepia" }));
    bad(M19Op::Vibrance, json!({ "vibrance": "10" }));
    bad(M19Op::WhiteBalance, json!({ "temperature": 101 }));
    bad(M19Op::ColorBalance, json!({ "preserveLuminosity": 1 }));
    bad(
        M19Op::ChannelMixer,
        json!({ "red": { "r": 100, "g": 0, "b": 0 } }),
    );
    bad(M19Op::Invert, json!({ "amount": 1 }));
    bad(M19Op::Posterize, json!({ "levels": 1 }));
    bad(M19Op::Threshold, json!({ "level": 0 }));
    bad(M19Op::Threshold, json!({ "level": 20.5 }));
    bad(M19Op::Threshold, json!({ "level": 256.0 }));
    good(M19Op::Threshold, json!({ "level": 20.0 }));
    bad(M19Op::GaussianBlur, json!({ "radius": 251 }));
    bad(M19Op::UnsharpMask, json!({ "radius": 0.05 }));
    bad(M19Op::Vignette, json!({ "feather": 101 }));
    bad(M19Op::Noise, json!({ "monochrome": "yes" }));
    bad(M19Op::Rotate, json!({ "angle": 181 }));
    bad(M19Op::Rotate, json!({ "size": { "w": 0, "h": 10 } }));
    bad(M19Op::AutoLevels, json!({ "clip": 11 }));
    bad(M19Op::AutoWhiteBalance, json!({ "amount": -1 }));

    // 登録済み全 19 操作の examples() はどれも範囲の中
    let engine = kura_engine::Engine::new().unwrap();
    let mut n = 0;
    for &op in &M19Op::ALL {
        let reg = engine
            .registry()
            .all()
            .into_iter()
            .find(|r| r.id() == op.id() && r.version() == op.version())
            .unwrap();
        for ex in reg.examples().unwrap() {
            good(op, ex.params.clone());
            n += 1;
        }
    }
    assert!(n >= 19, "M19 の例が {n} 個");
}

/// M19 の全 19 操作のシードが、それぞれ `Rendered` と `Refused` の両方に届き、すべて確認を通る（M19 段 8）。
#[test]
fn m19_args_seeds_reach_every_op() {
    use std::collections::BTreeMap;

    use kura_test_support::testing::m19_args::{
        M19ArgsHead, M19Op, M19Outcome, m19_args_case, m19_args_seeds,
    };
    let mut rendered: BTreeMap<M19Op, usize> = BTreeMap::new();
    let mut refused: BTreeMap<M19Op, usize> = BTreeMap::new();
    for (i, s) in m19_args_seeds().unwrap().iter().enumerate() {
        let op = M19ArgsHead::read(s).op();
        let got = m19_args_case(s).unwrap_or_else(|e| panic!("シード {i}（{}）：{e}", op.id()));
        match got {
            M19Outcome::Rendered => *rendered.entry(op).or_insert(0) += 1,
            M19Outcome::Refused => *refused.entry(op).or_insert(0) += 1,
        }
    }
    for &op in &M19Op::ALL {
        let r = rendered.get(&op).copied().unwrap_or(0);
        let x = refused.get(&op).copied().unwrap_or(0);
        assert!(r > 0, "{} のシードが Rendered に届いていません", op.id());
        assert!(x > 0, "{} のシードが Refused に届いていません", op.id());
    }
}

/// document・doc_parts・recipe の M19 種が、それぞれの対象の確認を通る（M19 段 8）。
#[test]
fn m19_seeds_pass_their_targets() {
    let all = targets();
    let get = |name: &str| {
        all.iter()
            .find(|(t, _)| *t == name)
            .map(|(_, s)| s.clone())
            .unwrap()
    };
    let m19 = |seeds: Vec<Vec<u8>>| -> Vec<Vec<u8>> {
        seeds
            .into_iter()
            .filter(|s| {
                let text = String::from_utf8_lossy(s);
                !text.contains("mask.")
                    && !text.contains("\"meta\":")
                    && (text.contains("adjust.exposure")
                        || text.contains("filter.gaussian_blur")
                        || text.contains("adjust.auto_levels"))
            })
            .collect()
    };
    let docs = m19(get("document"));
    assert_eq!(docs.len(), 3);
    for s in &docs {
        fuzz_document(s).unwrap();
    }
    let recipes = m19(recipe_seeds());
    assert_eq!(recipes.len(), 3);
    for s in &recipes {
        fuzz_recipe(s).unwrap();
    }
    for s in get("doc_parts") {
        fuzz_doc_parts(&s).unwrap();
    }
}

/// ICC プロファイルのシード（Display P3・sRGB v2・GraySrgb・CLUT・多言語 mluc）。
fn icc_seeds() -> Vec<Vec<u8>> {
    use kura_engine::imaging::linear::srgb_to_linear;

    let pack_s15 = |v: f64| ((v * 65_536.0).round() as i32).to_be_bytes();
    let xyz = |v: [f64; 3]| -> Vec<u8> {
        let mut t = b"XYZ \0\0\0\0".to_vec();
        for c in v {
            t.extend_from_slice(&pack_s15(c));
        }
        t
    };
    let desc_ascii = |text: &str| -> Vec<u8> {
        let mut b = text.as_bytes().to_vec();
        b.push(0);
        let mut t = b"desc\0\0\0\0".to_vec();
        t.extend_from_slice(&(b.len() as u32).to_be_bytes());
        t.extend_from_slice(&b);
        t
    };
    let mluc = |entries: &[(&[u8; 4], &str)]| -> Vec<u8> {
        let mut t = b"mluc\0\0\0\0".to_vec();
        t.extend_from_slice(&(entries.len() as u32).to_be_bytes());
        t.extend_from_slice(&12u32.to_be_bytes());
        let mut strings = Vec::new();
        let base = 16 + entries.len() * 12;
        for (loc, text) in entries {
            let utf16: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
            t.extend_from_slice(*loc);
            t.extend_from_slice(&(utf16.len() as u32).to_be_bytes());
            t.extend_from_slice(&((base + strings.len()) as u32).to_be_bytes());
            strings.extend_from_slice(&utf16);
        }
        t.extend_from_slice(&strings);
        t
    };
    let para_srgb = || -> Vec<u8> {
        let mut t = b"para\0\0\0\0".to_vec();
        t.extend_from_slice(&3u16.to_be_bytes());
        t.extend_from_slice(&0u16.to_be_bytes());
        for p in [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.040_45] {
            t.extend_from_slice(&pack_s15(p));
        }
        t
    };
    let curv_srgb = |n: usize| -> Vec<u8> {
        let mut t = b"curv\0\0\0\0".to_vec();
        t.extend_from_slice(&(n as u32).to_be_bytes());
        for i in 0..n {
            let y = (srgb_to_linear(i as f64 / (n - 1) as f64) * 65_535.0).round() as u16;
            t.extend_from_slice(&y.to_be_bytes());
        }
        t
    };
    let build = |cs: &[u8; 4], tags: &[(&[u8; 4], Vec<u8>)]| -> Vec<u8> {
        let mut h = vec![0u8; 128];
        h[16..20].copy_from_slice(cs);
        h[20..24].copy_from_slice(b"XYZ ");
        h[36..40].copy_from_slice(b"acsp");
        let mut table = (tags.len() as u32).to_be_bytes().to_vec();
        let mut body = Vec::new();
        let base = 132 + tags.len() * 12;
        for (sig, data) in tags {
            table.extend_from_slice(*sig);
            table.extend_from_slice(&((base + body.len()) as u32).to_be_bytes());
            table.extend_from_slice(&(data.len() as u32).to_be_bytes());
            body.extend_from_slice(data);
            while body.len() % 4 != 0 {
                body.push(0);
            }
        }
        let mut out = [h, table, body].concat();
        let len = out.len() as u32;
        out[0..4].copy_from_slice(&len.to_be_bytes());
        out
    };
    let trc = para_srgb();
    let lut = curv_srgb(64);
    let curv_linear = || -> Vec<u8> {
        let mut t = b"curv\0\0\0\0".to_vec();
        t.extend_from_slice(&0u32.to_be_bytes());
        t
    };
    let para_type = |func_type: u16, params: &[f64]| -> Vec<u8> {
        let mut t = b"para\0\0\0\0".to_vec();
        t.extend_from_slice(&func_type.to_be_bytes());
        t.extend_from_slice(&0u16.to_be_bytes());
        for &p in params {
            t.extend_from_slice(&pack_s15(p));
        }
        t
    };
    let p0 = para_type(0, &[2.2]);
    let p1 = para_type(1, &[2.2, 1.0, 0.0]);
    let p2 = para_type(2, &[2.2, 1.0, 0.0, 0.0]);
    let p4 = para_type(
        4,
        &[
            2.4,
            1.0 / 1.055,
            0.055 / 1.055,
            1.0 / 12.92,
            0.040_45,
            0.0,
            0.0,
        ],
    );
    vec![
        build(
            b"RGB ",
            &[
                (
                    b"desc",
                    mluc(&[(b"jaJP", "ディスプレイ P3"), (b"enUS", "Display P3")]),
                ),
                (b"wtpt", xyz([0.964_2, 1.0, 0.824_9])),
                (b"rXYZ", xyz([0.515_121, 0.241_196, -0.001_053])),
                (b"gXYZ", xyz([0.291_977, 0.692_245, 0.041_885])),
                (b"bXYZ", xyz([0.157_104, 0.066_574, 0.784_073])),
                (b"rTRC", trc.clone()),
                (b"gTRC", trc.clone()),
                (b"bTRC", trc.clone()),
            ],
        ),
        build(
            b"RGB ",
            &[
                (b"desc", desc_ascii("sRGB Profile")),
                (b"wtpt", xyz([0.950_45, 1.0, 1.089_05])),
                (b"rXYZ", xyz([0.436_07, 0.222_50, 0.013_93])),
                (b"gXYZ", xyz([0.385_06, 0.716_87, 0.097_10])),
                (b"bXYZ", xyz([0.143_07, 0.060_61, 0.714_17])),
                (b"rTRC", lut.clone()),
                (b"gTRC", lut.clone()),
                (b"bTRC", lut.clone()),
            ],
        ),
        build(
            b"GRAY",
            &[
                (b"desc", desc_ascii("Generic Gray Gamma 2.2 Profile")),
                (b"wtpt", xyz([0.950_45, 1.0, 1.089_05])),
                (b"kTRC", lut),
            ],
        ),
        build(
            b"RGB ",
            &[
                (b"desc", mluc(&[(b"enUS", "CLUT P3")])),
                (b"A2B0", vec![0u8; 32]),
            ],
        ),
        build(
            b"\0\0\0\0",
            &[(
                b"desc",
                mluc(&[(b"jaJP", "ディスプレイ P3"), (b"enUS", "Display P3")]),
            )],
        ),
        // M20 段 8：標準 Adobe RGB（curv n=1 563/256）・ProPhoto（para funcType 3）・線形 curv n=0・para 0/1/2/4・特異行列
        kura_engine::imaging::color::standard_icc(
            kura_engine::imaging::color::ColorSpace::AdobeRgb,
        )
        .as_ref()
        .clone(),
        kura_engine::imaging::color::standard_icc(
            kura_engine::imaging::color::ColorSpace::ProPhoto,
        )
        .as_ref()
        .clone(),
        build(
            b"RGB ",
            &[
                (b"desc", desc_ascii("Linear sRGB")),
                (b"wtpt", xyz([0.964_2, 1.0, 0.824_9])),
                (b"rXYZ", xyz([0.436_07, 0.222_50, 0.013_93])),
                (b"gXYZ", xyz([0.385_06, 0.716_87, 0.097_10])),
                (b"bXYZ", xyz([0.143_07, 0.060_61, 0.714_17])),
                (b"rTRC", curv_linear()),
                (b"gTRC", p0),
                (b"bTRC", p1),
            ],
        ),
        build(
            b"RGB ",
            &[
                (b"desc", desc_ascii("Para 2/4 RGB")),
                (b"wtpt", xyz([0.964_2, 1.0, 0.824_9])),
                (b"rXYZ", xyz([0.436_07, 0.222_50, 0.013_93])),
                (b"gXYZ", xyz([0.385_06, 0.716_87, 0.097_10])),
                (b"bXYZ", xyz([0.143_07, 0.060_61, 0.714_17])),
                (b"rTRC", p2),
                (b"gTRC", p4.clone()),
                (b"bTRC", p4),
            ],
        ),
        build(
            b"RGB ",
            &[
                (b"desc", desc_ascii("Singular Matrix")),
                (b"wtpt", xyz([0.964_2, 1.0, 0.824_9])),
                (b"rXYZ", xyz([0.321_4, 0.333_3, 0.275_0])),
                (b"gXYZ", xyz([0.321_4, 0.333_3, 0.275_0])),
                (b"bXYZ", xyz([0.321_4, 0.333_4, 0.274_9])),
                (b"rTRC", trc.clone()),
                (b"gTRC", trc.clone()),
                (b"bTRC", trc),
            ],
        ),
    ]
}

/// M20 の文書種（単一入力分岐・固定素材＋ダイヤモンド＋Display P3＋color.convert・0 入力文書）。
fn m20_seed_docs() -> [Graph; 3] {
    use kura_engine::Digest;
    use kura_engine::doc::{
        DecodeOptions, Expand, FormatChoice, InputId, InputRole, InputSlot, Node, NodeId, OutputId,
        OutputSpec, PortRef, RULES, SCHEMA, WorkingColorSpace,
    };

    // 1. 0 入力 image.blank と 2 入力 layer.blend の分岐文書
    let m20_blend_doc = {
        let mut g = Graph::new_single();
        g.nodes.push(Node {
            id: NodeId(1),
            op: "image.blank".into(),
            v: 1,
            params: json!({ "width": 16, "height": 12, "format": "rgba8", "color": [255, 0, 0, 128] }),
            inputs: vec![],
            seed: 0,
            enabled: true,
            meta: None,
        });
        g.nodes.push(Node {
            id: NodeId(2),
            op: "layer.blend".into(),
            v: 1,
            params: json!({ "mode": "normal", "opacity": 0.75, "offset": { "x": 2, "y": -1 } }),
            inputs: vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: NodeId(1) },
            ],
            seed: 0,
            enabled: true,
            meta: None,
        });
        g.outputs[0].from = PortRef::Node { id: NodeId(2) };
        g.next_id = 3;
        g
    };

    // 2. スキーマ 4：Display P3 作業色空間・固定素材 2 枚・ダイヤモンドマスク付き調整・color.convert
    let m20_diamond_fixed_doc = Graph {
        schema: SCHEMA,
        rules: RULES,
        inputs: vec![
            InputSlot {
                id: InputId(0),
                role: InputRole::Primary,
                decode: DecodeOptions::default(),
            },
            InputSlot {
                id: InputId(1),
                role: InputRole::Fixed {
                    hash: Digest([0xA1; 32]),
                },
                decode: DecodeOptions::default(),
            },
            InputSlot {
                id: InputId(2),
                role: InputRole::Fixed {
                    hash: Digest([0xA2; 32]),
                },
                decode: DecodeOptions::default(),
            },
        ],
        nodes: vec![
            Node {
                id: NodeId(1),
                op: "adjust.tone".into(),
                v: 1,
                params: json!({ "contrast": 12.0, "highlights": -10.0 }),
                inputs: vec![PortRef::Input { id: InputId(0) }],
                seed: 1,
                enabled: true,
                meta: None,
            },
            Node {
                id: NodeId(2),
                op: "layer.blend".into(),
                v: 1,
                params: json!({ "mode": "normal", "opacity": 0.85, "offset": { "x": 0, "y": 0 } }),
                inputs: vec![
                    PortRef::Input { id: InputId(0) },
                    PortRef::Node { id: NodeId(1) },
                    PortRef::Input { id: InputId(2) },
                ],
                seed: 2,
                enabled: true,
                meta: None,
            },
            Node {
                id: NodeId(3),
                op: "layer.blend".into(),
                v: 1,
                params: json!({ "mode": "normal", "opacity": 0.65, "offset": { "x": 3, "y": 2 } }),
                inputs: vec![
                    PortRef::Node { id: NodeId(2) },
                    PortRef::Input { id: InputId(1) },
                ],
                seed: 3,
                enabled: true,
                meta: None,
            },
            Node {
                id: NodeId(4),
                op: "color.convert".into(),
                v: 1,
                params: json!({ "target": "srgb" }),
                inputs: vec![PortRef::Node { id: NodeId(3) }],
                seed: 4,
                enabled: true,
                meta: None,
            },
        ],
        outputs: vec![OutputSpec {
            id: OutputId(0),
            from: PortRef::Node { id: NodeId(4) },
            format: FormatChoice::Keep,
            quantize: None,
            expand: Expand::One,
        }],
        next_id: 5,
        working_color_space: Some(WorkingColorSpace::DisplayP3),
    };

    // 3. スキーマ 4：0 入力文書（image.blank → adjust.vibrance → color.convert）
    let m20_zero_input_doc = Graph {
        schema: SCHEMA,
        rules: RULES,
        inputs: Vec::new(),
        nodes: vec![
            Node {
                id: NodeId(1),
                op: "image.blank".into(),
                v: 1,
                params: json!({ "width": 16, "height": 12, "format": "rgba8", "color": [80, 140, 200, 255] }),
                inputs: vec![],
                seed: 10,
                enabled: true,
                meta: None,
            },
            Node {
                id: NodeId(2),
                op: "adjust.vibrance".into(),
                v: 1,
                params: json!({ "vibrance": 15.0 }),
                inputs: vec![PortRef::Node { id: NodeId(1) }],
                seed: 11,
                enabled: true,
                meta: None,
            },
            Node {
                id: NodeId(3),
                op: "color.convert".into(),
                v: 1,
                params: json!({ "target": "displayP3" }),
                inputs: vec![PortRef::Node { id: NodeId(2) }],
                seed: 12,
                enabled: true,
                meta: None,
            },
        ],
        outputs: vec![OutputSpec {
            id: OutputId(0),
            from: PortRef::Node { id: NodeId(3) },
            format: FormatChoice::Keep,
            quantize: None,
            expand: Expand::One,
        }],
        next_id: 4,
        working_color_space: Some(WorkingColorSpace::Srgb),
    };

    [m20_blend_doc, m20_diamond_fixed_doc, m20_zero_input_doc]
}

/// M20 レシピ種用グラフ（固定素材なしの分岐ダイヤモンド＋任意マスク＋color.convert）。
fn m20_recipe_graph() -> Graph {
    use kura_engine::doc::{Node, NodeId, PortRef};
    let mut g = Graph::new_single();
    g.nodes.push(Node {
        id: NodeId(1),
        op: "adjust.tone".into(),
        v: 1,
        params: json!({ "contrast": 10.0, "shadows": 15.0 }),
        inputs: vec![PortRef::Input {
            id: kura_engine::doc::InputId(0),
        }],
        seed: 1,
        enabled: true,
        meta: None,
    });
    g.nodes.push(Node {
        id: NodeId(2),
        op: "image.blank".into(),
        v: 1,
        params: json!({ "width": 16, "height": 12, "format": "gray8", "color": [200, 200, 200, 255] }),
        inputs: vec![],
        seed: 2,
        enabled: true,
        meta: None,
    });
    g.nodes.push(Node {
        id: NodeId(3),
        op: "layer.blend".into(),
        v: 1,
        params: json!({ "mode": "normal", "opacity": 0.8, "offset": { "x": 0, "y": 0 } }),
        inputs: vec![
            PortRef::Input {
                id: kura_engine::doc::InputId(0),
            },
            PortRef::Node { id: NodeId(1) },
            PortRef::Node { id: NodeId(2) },
        ],
        seed: 3,
        enabled: true,
        meta: None,
    });
    g.nodes.push(Node {
        id: NodeId(4),
        op: "color.convert".into(),
        v: 1,
        params: json!({ "target": "displayP3" }),
        inputs: vec![PortRef::Node { id: NodeId(3) }],
        seed: 4,
        enabled: true,
        meta: None,
    });
    g.outputs[0].from = PortRef::Node { id: NodeId(4) };
    g.next_id = 5;
    g
}

/// `m20_args` の凍結した範囲の判定（`out_of_frozen_range`）が、範囲の外・型の違い・未知の項目を見分け、
/// 全 3 操作の登録済み例はどれも範囲の中と判定する（M20 段 8）。
#[test]
fn m20_args_frozen_range_sees_each_kind() {
    use kura_test_support::testing::m20_args::{M20Op, out_of_frozen_range};
    let bad = |op: M20Op, v: serde_json::Value| {
        assert!(
            out_of_frozen_range(op, &v, 128).is_some(),
            "{} を外と言いません：{v}",
            op.id()
        );
    };
    let good = |op: M20Op, v: serde_json::Value| {
        assert_eq!(out_of_frozen_range(op, &v, 128), None, "{}：{v}", op.id());
    };
    bad(M20Op::Blank, json!({ "width": 0 }));
    bad(M20Op::Blank, json!({ "height": 129 }));
    bad(M20Op::Blank, json!({ "format": "indexed8" }));
    bad(M20Op::Blank, json!({ "color": [0, 0, 0] }));
    bad(M20Op::Blank, json!({ "color": [0, 0, 0, 256] }));
    bad(M20Op::Blank, json!({ "x": 1 }));
    good(
        M20Op::Blank,
        json!({ "width": 16, "height": 16, "format": "rgba8", "color": [0, 0, 0, 0] }),
    );

    bad(M20Op::Blend, json!({ "mode": "bogus" }));
    bad(M20Op::Blend, json!({ "composite": "xor" }));
    bad(
        M20Op::Blend,
        json!({ "composite": "mix", "mode": "multiply" }),
    );
    bad(
        M20Op::Blend,
        json!({ "composite": "mix", "offset": { "x": 1, "y": 0 } }),
    );
    bad(M20Op::Blend, json!({ "opacity": -0.01 }));
    bad(M20Op::Blend, json!({ "opacity": 1.01 }));
    bad(M20Op::Blend, json!({ "offset": { "x": 0 } }));
    bad(
        M20Op::Blend,
        json!({ "offset": { "x": 0, "y": kura_engine::geom::COORD_LIMIT + 1 } }),
    );
    bad(M20Op::Blend, json!({ "x": 1 }));
    good(
        M20Op::Blend,
        json!({ "mode": "multiply", "composite": "atop", "opacity": 0.5 }),
    );
    good(
        M20Op::Blend,
        json!({ "mode": "normal", "opacity": 0.5, "offset": { "x": -10, "y": 20 } }),
    );

    bad(M20Op::ColorConvert, json!({}));
    bad(M20Op::ColorConvert, json!({ "target": "cmyk" }));
    bad(M20Op::ColorConvert, json!({ "target": "srgb", "x": 1 }));
    good(M20Op::ColorConvert, json!({ "target": "proPhoto" }));

    let engine = kura_engine::Engine::new().unwrap();
    let default_max_dim = kura_engine::Limits::default().max_dim;
    let mut n = 0;
    for &op in &M20Op::ALL {
        let reg = engine
            .registry()
            .all()
            .into_iter()
            .find(|r| r.id() == op.id() && r.version() == op.version())
            .unwrap();
        for ex in reg.examples().unwrap() {
            assert_eq!(
                out_of_frozen_range(op, &ex.params, default_max_dim),
                None,
                "{}：{}",
                op.id(),
                ex.params
            );
            n += 1;
        }
    }
    assert!(n >= 6, "M20 の例が {n} 個");
}

/// M20 の全 3 操作のシードが、それぞれ `Rendered` と `Refused` の両方に届き、すべて確認を通る（M20 段 8）。
#[test]
fn m20_args_seeds_reach_every_op() {
    use std::collections::BTreeMap;

    use kura_test_support::testing::m20_args::{
        M20ArgsHead, M20Op, M20Outcome, m20_args_case, m20_args_seeds,
    };
    let mut rendered: BTreeMap<M20Op, usize> = BTreeMap::new();
    let mut refused: BTreeMap<M20Op, usize> = BTreeMap::new();
    for (i, s) in m20_args_seeds().unwrap().iter().enumerate() {
        let op = M20ArgsHead::read(s).op();
        let got = m20_args_case(s).unwrap_or_else(|e| panic!("シード {i}（{}）：{e}", op.id()));
        match got {
            M20Outcome::Rendered => *rendered.entry(op).or_insert(0) += 1,
            M20Outcome::Refused => *refused.entry(op).or_insert(0) += 1,
        }
    }
    for &op in &M20Op::ALL {
        let r = rendered.get(&op).copied().unwrap_or(0);
        let x = refused.get(&op).copied().unwrap_or(0);
        assert!(r > 0, "{} のシードが Rendered に届いていません", op.id());
        assert!(x > 0, "{} のシードが Refused に届いていません", op.id());
    }
}

/// document・doc_parts・recipe・icc の M20 種（スキーマ 4・分岐・固定素材・作業色空間）が
/// それぞれの対象の確認を通る（M20 段 8）。
#[test]
fn m20_seeds_pass_their_targets() {
    let all = targets();
    let get = |name: &str| {
        all.iter()
            .find(|(t, _)| *t == name)
            .map(|(_, s)| s.clone())
            .unwrap()
    };
    let m20_docs: Vec<Vec<u8>> = get("document")
        .into_iter()
        .filter(|s| {
            let text = String::from_utf8_lossy(s);
            !text.contains("mask.")
                && !text.contains("\"meta\":")
                && (text.contains("layer.blend") || text.contains("color.convert"))
        })
        .collect();
    assert_eq!(m20_docs.len(), 3);
    for s in &m20_docs {
        fuzz_document(s).unwrap();
    }
    let m20_recipes: Vec<Vec<u8>> = recipe_seeds()
        .into_iter()
        .filter(|s| {
            let text = String::from_utf8_lossy(s);
            !text.contains("mask.") && !text.contains("\"meta\":") && text.contains("layer.blend")
        })
        .collect();
    assert_eq!(m20_recipes.len(), 1);
    for s in &m20_recipes {
        fuzz_recipe(s).unwrap();
    }
    // 固定素材を含むレシピはファズでも落ちずに安全拒否されること
    let [_, fixed_doc, _] = m20_seed_docs();
    let bad_recipe = json!({
        "schema": 1,
        "name": "fixed",
        "description": "",
        "kind": "each",
        "graph": serde_json::from_slice::<serde_json::Value>(&fixed_doc.to_canonical_json().unwrap()).unwrap(),
        "bindings": []
    });
    fuzz_recipe(&serde_json::to_vec(&bad_recipe).unwrap()).unwrap();
    for s in get("icc") {
        fuzz_icc(&s).unwrap();
    }
}

/// M21 の文書種（マスク付き調整ダイヤモンド・`mask.fill`＋`mask.erase`・`mask.shape(empty)→mask.paint`）。
fn m21_seed_docs() -> [Graph; 3] {
    use kura_engine::doc::{InputId, Node, NodeId, PortRef};
    use kura_engine::geom::IPoint;
    use kura_engine::paint::{FixedPointList, PointList};

    // 1. マスク付き調整ダイヤモンド（mask.shape(path) ＋ mask.combine ＋ mask.refine ＋ layer.blend）
    let m21_diamond_doc = {
        let mut g = Graph::new_single();
        let poly = FixedPointList(vec![
            IPoint {
                x: 2 * 256,
                y: 2 * 256,
            },
            IPoint {
                x: 14 * 256,
                y: 3 * 256,
            },
            IPoint {
                x: 11 * 256,
                y: 12 * 256,
            },
        ]);
        g.nodes.push(Node {
            id: NodeId(1),
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.45 }),
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 1,
            enabled: true,
            meta: None,
        });
        g.nodes.push(Node {
            id: NodeId(2),
            op: "mask.shape".into(),
            v: 1,
            params: json!({ "kind": "path", "path": [poly], "fillRule": "nonzero", "antialias": true, "format": "gray8" }),
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 2,
            enabled: true,
            meta: None,
        });
        g.nodes.push(Node {
            id: NodeId(3),
            op: "mask.shape".into(),
            v: 1,
            params: json!({ "kind": "ellipse", "rect": { "x": 1024, "y": 512, "w": 2048, "h": 1536 }, "antialias": true, "format": "gray8" }),
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 3,
            enabled: true,
            meta: None,
        });
        g.nodes.push(Node {
            id: NodeId(4),
            op: "mask.combine".into(),
            v: 1,
            params: json!({ "mode": "add" }),
            inputs: vec![
                PortRef::Node { id: NodeId(2) },
                PortRef::Node { id: NodeId(3) },
            ],
            seed: 4,
            enabled: true,
            meta: None,
        });
        g.nodes.push(Node {
            id: NodeId(5),
            op: "mask.refine".into(),
            v: 1,
            params: json!({ "morph": 2, "feather": 1.5, "invert": false }),
            inputs: vec![PortRef::Node { id: NodeId(4) }],
            seed: 5,
            enabled: true,
            meta: None,
        });
        g.nodes.push(Node {
            id: NodeId(6),
            op: "layer.blend".into(),
            v: 1,
            params: json!({ "mode": "normal", "opacity": 0.85, "offset": { "x": 0, "y": 0 } }),
            inputs: vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: NodeId(1) },
                PortRef::Node { id: NodeId(5) },
            ],
            seed: 6,
            enabled: true,
            meta: None,
        });
        g.outputs[0].from = PortRef::Node { id: NodeId(6) };
        g.next_id = 7;
        g
    };

    // 2. mask.wand → mask.fill → mask.color_range → mask.erase
    let m21_fill_erase_doc = {
        let mut g = Graph::new_single();
        g.nodes.push(Node {
            id: NodeId(1),
            op: "mask.wand".into(),
            v: 1,
            params: json!({ "at": { "x": 4, "y": 4 }, "tolerance": 32, "connectivity": "four", "contiguous": true, "format": "gray8" }),
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 10,
            enabled: true,
            meta: None,
        });
        g.nodes.push(Node {
            id: NodeId(2),
            op: "mask.fill".into(),
            v: 1,
            params: json!({ "color": [220, 120, 60, 200], "opacity": 0.75, "blend": "replace" }),
            inputs: vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: NodeId(1) },
            ],
            seed: 11,
            enabled: true,
            meta: None,
        });
        g.nodes.push(Node {
            id: NodeId(3),
            op: "mask.color_range".into(),
            v: 1,
            params: json!({ "color": [100, 140, 180], "tolerance": 40, "softness": 16, "format": "gray8" }),
            inputs: vec![PortRef::Node { id: NodeId(2) }],
            seed: 12,
            enabled: true,
            meta: None,
        });
        g.nodes.push(Node {
            id: NodeId(4),
            op: "mask.erase".into(),
            v: 1,
            params: json!({ "opacity": 0.6 }),
            inputs: vec![
                PortRef::Node { id: NodeId(2) },
                PortRef::Node { id: NodeId(3) },
            ],
            seed: 13,
            enabled: true,
            meta: None,
        });
        g.outputs[0].from = PortRef::Node { id: NodeId(4) };
        g.next_id = 5;
        g
    };

    // 3. mask.shape(empty) → mask.paint → mask.refine → layer.blend（新規筆マスク構成）
    let m21_paint_doc = {
        let mut g = Graph::new_single();
        let pts = PointList(vec![IPoint { x: 2, y: 2 }, IPoint { x: 10, y: 8 }]).pack();
        g.nodes.push(Node {
            id: NodeId(1),
            op: "adjust.tone".into(),
            v: 1,
            params: json!({ "contrast": 14.0 }),
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 20,
            enabled: true,
            meta: None,
        });
        g.nodes.push(Node {
            id: NodeId(2),
            op: "mask.shape".into(),
            v: 1,
            params: json!({ "kind": "empty", "format": "gray8" }),
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 21,
            enabled: true,
            meta: None,
        });
        g.nodes.push(Node {
            id: NodeId(3),
            op: "mask.paint".into(),
            v: 1,
            params: json!({ "actions": [{ "mode": "add", "value": 255, "brush": { "shape": "circle", "size": 5 }, "points": pts }] }),
            inputs: vec![PortRef::Node { id: NodeId(2) }],
            seed: 22,
            enabled: true,
            meta: None,
        });
        g.nodes.push(Node {
            id: NodeId(4),
            op: "mask.refine".into(),
            v: 1,
            params: json!({ "morph": 0, "feather": 2.0, "invert": true }),
            inputs: vec![PortRef::Node { id: NodeId(3) }],
            seed: 23,
            enabled: true,
            meta: None,
        });
        g.nodes.push(Node {
            id: NodeId(5),
            op: "layer.blend".into(),
            v: 1,
            params: json!({ "mode": "normal", "opacity": 0.9, "offset": { "x": 0, "y": 0 } }),
            inputs: vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: NodeId(1) },
                PortRef::Node { id: NodeId(4) },
            ],
            seed: 24,
            enabled: true,
            meta: None,
        });
        g.outputs[0].from = PortRef::Node { id: NodeId(5) };
        g.next_id = 6;
        g
    };

    [m21_diamond_doc, m21_fill_erase_doc, m21_paint_doc]
}

/// M21 レシピ種用グラフ（Origin::Free の `mask.color_range` を使ったマスク付き調整＋`mask.fill`＋`mask.erase`）。
fn m21_recipe_graph() -> Graph {
    use kura_engine::doc::{InputId, Node, NodeId, PortRef};
    let mut g = Graph::new_single();
    let in0 = PortRef::Input { id: InputId(0) };
    g.nodes.push(Node {
        id: NodeId(1),
        op: "adjust.exposure".into(),
        v: 1,
        params: json!({ "ev": 0.35 }),
        inputs: vec![in0],
        seed: 1,
        enabled: true,
        meta: None,
    });
    g.nodes.push(Node {
        id: NodeId(2),
        op: "mask.color_range".into(),
        v: 1,
        params: json!({ "color": [110, 140, 180], "tolerance": 36, "softness": 16, "format": "gray8" }),
        inputs: vec![in0],
        seed: 2,
        enabled: true,
        meta: None,
    });
    g.nodes.push(Node {
        id: NodeId(3),
        op: "mask.refine".into(),
        v: 1,
        params: json!({ "morph": 1, "feather": 2.0, "invert": false }),
        inputs: vec![PortRef::Node { id: NodeId(2) }],
        seed: 3,
        enabled: true,
        meta: None,
    });
    g.nodes.push(Node {
        id: NodeId(4),
        op: "layer.blend".into(),
        v: 1,
        params: json!({ "mode": "normal", "opacity": 0.85, "offset": { "x": 0, "y": 0 } }),
        inputs: vec![
            in0,
            PortRef::Node { id: NodeId(1) },
            PortRef::Node { id: NodeId(3) },
        ],
        seed: 4,
        enabled: true,
        meta: None,
    });
    g.nodes.push(Node {
        id: NodeId(5),
        op: "mask.fill".into(),
        v: 1,
        params: json!({ "color": [220, 120, 60, 200], "opacity": 0.5, "blend": "over" }),
        inputs: vec![
            PortRef::Node { id: NodeId(4) },
            PortRef::Node { id: NodeId(2) },
        ],
        seed: 5,
        enabled: true,
        meta: None,
    });
    g.nodes.push(Node {
        id: NodeId(6),
        op: "mask.erase".into(),
        v: 1,
        params: json!({ "opacity": 0.4 }),
        inputs: vec![
            PortRef::Node { id: NodeId(5) },
            PortRef::Node { id: NodeId(3) },
        ],
        seed: 6,
        enabled: true,
        meta: None,
    });
    g.outputs[0].from = PortRef::Node { id: NodeId(6) };
    g.next_id = 7;
    g
}

/// `m21_args` の凍結した範囲の判定（`out_of_frozen_range`）が、範囲の外・型の違い・不正文字列・未知の項目を見分け、
/// 全 8 操作の登録済み例はどれも範囲の中と判定する（M21 段 7）。
#[test]
fn m21_args_frozen_range_sees_each_kind() {
    use kura_test_support::testing::m21_args::{M21Op, out_of_frozen_range};
    let bad = |op: M21Op, v: serde_json::Value| {
        assert!(
            out_of_frozen_range(op, &v).is_some(),
            "{} を外と言いません：{v}",
            op.id()
        );
    };
    let good = |op: M21Op, v: serde_json::Value| {
        assert_eq!(out_of_frozen_range(op, &v), None, "{}：{v}", op.id());
    };
    bad(M21Op::Shape, json!({ "kind": "star" }));
    bad(M21Op::Shape, json!({ "rect": { "x": 0, "y": 0, "w": 1 } }));
    bad(
        M21Op::Shape,
        json!({ "rect": { "x": kura_engine::geom::FIXED_COORD_LIMIT + 1, "y": 0, "w": 256, "h": 256 } }),
    );
    bad(M21Op::Shape, json!({ "path": ["!!!"] }));
    bad(M21Op::Shape, json!({ "fillRule": "winding" }));
    bad(M21Op::Shape, json!({ "format": "rgb8" }));
    good(M21Op::Shape, json!({ "kind": "empty", "format": "gray16" }));

    bad(
        M21Op::Paint,
        json!({ "actions": [{ "mode": "add", "brush": { "shape": "circle", "size": 0 }, "points": "AAA" }] }),
    );
    bad(
        M21Op::Paint,
        json!({ "actions": [{ "mode": "add", "brush": { "shape": "circle", "size": 3 }, "points": "" }] }),
    );
    bad(
        M21Op::Paint,
        json!({ "actions": [{ "mode": "xor", "brush": { "shape": "circle", "size": 3 }, "points": "AAA" }] }),
    );
    good(
        M21Op::Paint,
        json!({ "actions": [{ "mode": "subtract", "value": 128, "brush": { "shape": "square", "size": 4 }, "points": "AAA" }] }),
    );

    bad(M21Op::Combine, json!({ "mode": "xor" }));
    good(M21Op::Combine, json!({ "mode": "intersect" }));

    bad(M21Op::Refine, json!({ "morph": -101 }));
    bad(M21Op::Refine, json!({ "morph": 101 }));
    bad(M21Op::Refine, json!({ "feather": 250.5 }));
    bad(M21Op::Refine, json!({ "invert": 1 }));
    good(
        M21Op::Refine,
        json!({ "morph": -100, "feather": 250.0, "invert": true }),
    );

    bad(M21Op::Wand, json!({ "tolerance": 256 }));
    bad(M21Op::Wand, json!({ "connectivity": "six" }));
    bad(M21Op::Wand, json!({ "at": { "x": 0 } }));
    good(
        M21Op::Wand,
        json!({ "at": { "x": 0, "y": 0 }, "tolerance": 0, "connectivity": "eight", "contiguous": false }),
    );

    bad(M21Op::ColorRange, json!({ "color": [0, 0, 0, 255] }));
    bad(M21Op::ColorRange, json!({ "softness": 256 }));
    good(
        M21Op::ColorRange,
        json!({ "color": [10, 20, 30], "tolerance": 255, "softness": 0 }),
    );

    bad(M21Op::Fill, json!({ "color": [0, 0, 0] }));
    bad(M21Op::Fill, json!({ "opacity": 1.01 }));
    bad(M21Op::Fill, json!({ "blend": "multiply" }));
    good(
        M21Op::Fill,
        json!({ "color": [1, 2, 3, 4], "opacity": 0.5, "blend": "replace" }),
    );

    bad(M21Op::Erase, json!({ "opacity": -0.01 }));
    bad(M21Op::Erase, json!({ "opacity": 1.5 }));
    good(M21Op::Erase, json!({ "opacity": 0.0 }));

    let engine = kura_engine::Engine::new().unwrap();
    let mut n = 0;
    for &op in &M21Op::ALL {
        let reg = engine
            .registry()
            .all()
            .into_iter()
            .find(|r| r.id() == op.id() && r.version() == op.version())
            .unwrap();
        for ex in reg.examples().unwrap() {
            good(op, ex.params.clone());
            n += 1;
        }
    }
    assert!(n >= 24, "M21 の例が {n} 個");
}

/// M21 の全 8 操作のシードが、それぞれ `Rendered` と `Refused` の両方に届き、すべて確認を通る（M21 段 7）。
#[test]
fn m21_args_seeds_reach_every_op() {
    use std::collections::BTreeMap;

    use kura_test_support::testing::m21_args::{
        M21ArgsHead, M21Op, M21Outcome, m21_args_case, m21_args_seeds,
    };
    let mut rendered: BTreeMap<M21Op, usize> = BTreeMap::new();
    let mut refused: BTreeMap<M21Op, usize> = BTreeMap::new();
    for (i, s) in m21_args_seeds().unwrap().iter().enumerate() {
        let op = M21ArgsHead::read(s).op();
        let got = m21_args_case(s).unwrap_or_else(|e| panic!("シード {i}（{}）：{e}", op.id()));
        match got {
            M21Outcome::Rendered => *rendered.entry(op).or_insert(0) += 1,
            M21Outcome::Refused => *refused.entry(op).or_insert(0) += 1,
        }
    }
    for &op in &M21Op::ALL {
        let r = rendered.get(&op).copied().unwrap_or(0);
        let x = refused.get(&op).copied().unwrap_or(0);
        assert!(r > 0, "{} のシードが Rendered に届いていません", op.id());
        assert!(x > 0, "{} のシードが Refused に届いていません", op.id());
    }
}

/// document・doc_parts・recipe の M21 種が、それぞれの対象の確認を通る（M21 段 7）。
#[test]
fn m21_seeds_pass_their_targets() {
    let all = targets();
    let get = |name: &str| {
        all.iter()
            .find(|(t, _)| *t == name)
            .map(|(_, s)| s.clone())
            .unwrap()
    };
    let m21_docs: Vec<Vec<u8>> = get("document")
        .into_iter()
        .filter(|s| {
            let text = String::from_utf8_lossy(s);
            text.contains("mask.") && !text.contains("\"selectionTransform\"")
        })
        .collect();
    assert_eq!(m21_docs.len(), 3);
    for s in &m21_docs {
        fuzz_document(s).unwrap();
    }
    let m21_recipes: Vec<Vec<u8>> = recipe_seeds()
        .into_iter()
        .filter(|s| {
            let text = String::from_utf8_lossy(s);
            text.contains("mask.") && !text.contains("\"selectionTransform\"")
        })
        .collect();
    assert_eq!(m21_recipes.len(), 1);
    for s in &m21_recipes {
        fuzz_recipe(s).unwrap();
    }
    for s in get("doc_parts") {
        fuzz_doc_parts(&s).unwrap();
    }
}

/// M22 のスキーマ 5 文書種（非通常合成モード＋`NodeMeta`、`ClippedBase`＋`atop`、`IsolatedGroup`＋`PassThroughGroup` `mix`）。
fn m22_seed_docs() -> [Graph; 3] {
    use kura_engine::doc::{InputId, LayerRole, Node, NodeId, NodeMeta, PortRef};

    let meta = |name: &str, role: LayerRole, locked: bool| {
        Some(NodeMeta {
            name: Some(name.into()),
            locked,
            role: Some(role),
        })
    };

    // 1. 非通常合成モード（overlay + softLight + color + luminosity）＋ NodeMeta
    let m22_modes_doc = {
        let mut g = Graph::new_single();
        let in0 = PortRef::Input { id: InputId(0) };
        g.nodes.push(Node {
            id: NodeId(1),
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.35 }),
            inputs: vec![in0],
            seed: 1,
            enabled: true,
            meta: None,
        });
        g.nodes.push(Node {
            id: NodeId(2),
            op: "layer.blend".into(),
            v: 2,
            params: json!({ "mode": "overlay", "opacity": 0.75, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
            inputs: vec![in0, PortRef::Node { id: NodeId(1) }],
            seed: 2,
            enabled: true,
            meta: meta("オーバーレイ調整", LayerRole::Adjustment, false),
        });
        g.nodes.push(Node {
            id: NodeId(3),
            op: "adjust.hsl".into(),
            v: 1,
            params: json!({ "mode": "adjust", "saturation": 18.0 }),
            inputs: vec![PortRef::Node { id: NodeId(2) }],
            seed: 3,
            enabled: true,
            meta: None,
        });
        g.nodes.push(Node {
            id: NodeId(4),
            op: "layer.blend".into(),
            v: 2,
            params: json!({ "mode": "color", "opacity": 0.6, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
            inputs: vec![PortRef::Node { id: NodeId(2) }, PortRef::Node { id: NodeId(3) }],
            seed: 4,
            enabled: true,
            meta: meta("カラー仕上げ", LayerRole::Adjustment, true),
        });
        g.outputs[0].from = PortRef::Node { id: NodeId(4) };
        g.next_id = 5;
        g
    };

    // 2. §22.3 ClippedBase（疎な image.blank B0 ＋ L0_place ＋ atop クリップ子）
    let m22_clip_doc = {
        let mut g = Graph::new_single();
        let in0 = PortRef::Input { id: InputId(0) };
        g.nodes.push(Node {
            id: NodeId(1),
            op: "image.blank".into(),
            v: 1,
            params: json!({ "width": 16, "height": 12, "format": "rgba8", "color": [0, 0, 0, 0] }),
            inputs: vec![],
            seed: 10,
            enabled: true,
            meta: None,
        });
        g.nodes.push(Node {
            id: NodeId(2),
            op: "image.blank".into(),
            v: 1,
            params: json!({ "width": 10, "height": 8, "format": "rgba8", "color": [220, 80, 40, 220] }),
            inputs: vec![],
            seed: 11,
            enabled: true,
            meta: None,
        });
        g.nodes.push(Node {
            id: NodeId(3),
            op: "layer.blend".into(),
            v: 2,
            params: json!({ "mode": "normal", "opacity": 1.0, "offset": { "x": 2, "y": 2 }, "composite": "over" }),
            inputs: vec![PortRef::Node { id: NodeId(1) }, PortRef::Node { id: NodeId(2) }],
            seed: 12,
            enabled: true,
            meta: None,
        });
        g.nodes.push(Node {
            id: NodeId(4),
            op: "image.blank".into(),
            v: 1,
            params: json!({ "width": 16, "height": 12, "format": "rgba8", "color": [40, 140, 230, 200] }),
            inputs: vec![],
            seed: 13,
            enabled: true,
            meta: None,
        });
        g.nodes.push(Node {
            id: NodeId(5),
            op: "layer.blend".into(),
            v: 2,
            params: json!({ "mode": "softLight", "opacity": 0.85, "offset": { "x": 0, "y": 0 }, "composite": "atop" }),
            inputs: vec![PortRef::Node { id: NodeId(3) }, PortRef::Node { id: NodeId(4) }],
            seed: 14,
            enabled: true,
            meta: meta("クリップ子", LayerRole::Pixel, false),
        });
        g.nodes.push(Node {
            id: NodeId(6),
            op: "layer.blend".into(),
            v: 2,
            params: json!({ "mode": "normal", "opacity": 0.9, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
            inputs: vec![in0, PortRef::Node { id: NodeId(5) }],
            seed: 15,
            enabled: true,
            meta: meta("クリップ基底", LayerRole::ClippedBase, false),
        });
        g.outputs[0].from = PortRef::Node { id: NodeId(6) };
        g.next_id = 7;
        g
    };

    // 3. IsolatedGroup ＋ PassThroughGroup（composite = "mix"）
    let m22_groups_doc = {
        let mut g = Graph::new_single();
        let in0 = PortRef::Input { id: InputId(0) };
        g.nodes.push(Node {
            id: NodeId(1),
            op: "image.blank".into(),
            v: 1,
            params: json!({ "width": 16, "height": 12, "format": "rgba8", "color": [0, 0, 0, 0] }),
            inputs: vec![],
            seed: 20,
            enabled: true,
            meta: None,
        });
        g.nodes.push(Node {
            id: NodeId(2),
            op: "image.blank".into(),
            v: 1,
            params: json!({ "width": 8, "height": 8, "format": "rgba8", "color": [200, 180, 60, 210] }),
            inputs: vec![],
            seed: 21,
            enabled: true,
            meta: None,
        });
        g.nodes.push(Node {
            id: NodeId(3),
            op: "layer.blend".into(),
            v: 2,
            params: json!({ "mode": "screen", "opacity": 0.8, "offset": { "x": 3, "y": 2 }, "composite": "over" }),
            inputs: vec![PortRef::Node { id: NodeId(1) }, PortRef::Node { id: NodeId(2) }],
            seed: 22,
            enabled: true,
            meta: meta("分離子", LayerRole::Pixel, false),
        });
        g.nodes.push(Node {
            id: NodeId(4),
            op: "layer.blend".into(),
            v: 2,
            params: json!({ "mode": "multiply", "opacity": 0.85, "offset": { "x": 1, "y": 1 }, "composite": "over" }),
            inputs: vec![in0, PortRef::Node { id: NodeId(3) }],
            seed: 23,
            enabled: true,
            meta: meta("分離グループ", LayerRole::IsolatedGroup, false),
        });
        g.nodes.push(Node {
            id: NodeId(5),
            op: "adjust.tone".into(),
            v: 1,
            params: json!({ "contrast": 12.0 }),
            inputs: vec![PortRef::Node { id: NodeId(4) }],
            seed: 24,
            enabled: true,
            meta: None,
        });
        g.nodes.push(Node {
            id: NodeId(6),
            op: "layer.blend".into(),
            v: 2,
            params: json!({ "mode": "luminosity", "opacity": 0.7, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
            inputs: vec![PortRef::Node { id: NodeId(4) }, PortRef::Node { id: NodeId(5) }],
            seed: 25,
            enabled: true,
            meta: meta("通過内調整", LayerRole::Adjustment, false),
        });
        g.nodes.push(Node {
            id: NodeId(7),
            op: "layer.blend".into(),
            v: 2,
            params: json!({ "mode": "normal", "opacity": 0.9, "offset": { "x": 0, "y": 0 }, "composite": "mix" }),
            inputs: vec![PortRef::Node { id: NodeId(4) }, PortRef::Node { id: NodeId(6) }],
            seed: 26,
            enabled: true,
            meta: meta("通過グループ", LayerRole::PassThroughGroup, false),
        });
        g.outputs[0].from = PortRef::Node { id: NodeId(7) };
        g.next_id = 8;
        g
    };

    [m22_modes_doc, m22_clip_doc, m22_groups_doc]
}

/// M22 レシピ種用グラフ（スキーマ 5 `NodeMeta`・`layer.blend` v2 非通常モード・通過グループ `composite = "mix"`。固定素材なし）。
fn m22_recipe_graph() -> Graph {
    use kura_engine::doc::{InputId, LayerRole, Node, NodeId, NodeMeta, PortRef};
    let mut g = Graph::new_single();
    let in0 = PortRef::Input { id: InputId(0) };
    g.nodes.push(Node {
        id: NodeId(1),
        op: "adjust.exposure".into(),
        v: 1,
        params: json!({ "ev": 0.25 }),
        inputs: vec![in0],
        seed: 1,
        enabled: true,
        meta: None,
    });
    g.nodes.push(Node {
        id: NodeId(2),
        op: "layer.blend".into(),
        v: 2,
        params: json!({ "mode": "overlay", "opacity": 0.7, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
        inputs: vec![in0, PortRef::Node { id: NodeId(1) }],
        seed: 2,
        enabled: true,
        meta: Some(NodeMeta {
            name: Some("コントラスト重ね".into()),
            locked: false,
            role: Some(LayerRole::Adjustment),
        }),
    });
    g.nodes.push(Node {
        id: NodeId(3),
        op: "adjust.hsl".into(),
        v: 1,
        params: json!({ "mode": "adjust", "saturation": 10.0 }),
        inputs: vec![PortRef::Node { id: NodeId(2) }],
        seed: 3,
        enabled: true,
        meta: None,
    });
    g.nodes.push(Node {
        id: NodeId(4),
        op: "layer.blend".into(),
        v: 2,
        params: json!({ "mode": "color", "opacity": 0.55, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
        inputs: vec![PortRef::Node { id: NodeId(2) }, PortRef::Node { id: NodeId(3) }],
        seed: 4,
        enabled: true,
        meta: Some(NodeMeta {
            name: Some("色調仕上げ".into()),
            locked: false,
            role: Some(LayerRole::Adjustment),
        }),
    });
    g.nodes.push(Node {
        id: NodeId(5),
        op: "layer.blend".into(),
        v: 2,
        params: json!({ "mode": "normal", "opacity": 0.85, "offset": { "x": 0, "y": 0 }, "composite": "mix" }),
        inputs: vec![in0, PortRef::Node { id: NodeId(4) }],
        seed: 5,
        enabled: true,
        meta: Some(NodeMeta {
            name: Some("仕上げグループ".into()),
            locked: false,
            role: Some(LayerRole::PassThroughGroup),
        }),
    });
    g.outputs[0].from = PortRef::Node { id: NodeId(5) };
    g.next_id = 6;
    g
}

/// `m22_args` の凍結範囲判定（`out_of_frozen_range`）が v1/v2 の境界と登録済み `layer.blend` v2 例を正しく判定する（M22 段 7）。
#[test]
fn m22_args_frozen_range_sees_each_kind() {
    use kura_test_support::testing::m22_args::{BLEND_MODES_V2, out_of_frozen_range};
    // v1: normal + offset + opacity のみ許可、composite や multiply は拒否
    assert_eq!(
        out_of_frozen_range(
            1,
            &json!({ "mode": "normal", "opacity": 0.5, "offset": { "x": 0, "y": 0 } })
        ),
        None
    );
    assert!(out_of_frozen_range(1, &json!({ "mode": "multiply" })).is_some());
    assert!(out_of_frozen_range(1, &json!({ "composite": "over" })).is_some());
    // v2: 全 20 モード許可、mix は normal & offset=(0,0) 限定
    for m in BLEND_MODES_V2 {
        assert_eq!(
            out_of_frozen_range(
                2,
                &json!({ "mode": m, "opacity": 0.8, "offset": { "x": -1, "y": 2 }, "composite": "atop" })
            ),
            None
        );
    }
    assert_eq!(
        out_of_frozen_range(
            2,
            &json!({ "mode": "normal", "opacity": 0.5, "offset": { "x": 0, "y": 0 }, "composite": "mix" })
        ),
        None
    );
    assert_eq!(
        out_of_frozen_range(
            2,
            &json!({ "mode": "overlay", "opacity": 0.75, "offset": { "x": -0.0, "y": 1 }, "composite": "over" })
        ),
        None
    );
    assert!(out_of_frozen_range(2, &json!({ "mode": "multiply", "composite": "mix" })).is_some());
    assert!(
        out_of_frozen_range(
            2,
            &json!({ "mode": "normal", "offset": { "x": 1, "y": 0 }, "composite": "mix" })
        )
        .is_some()
    );
    assert!(out_of_frozen_range(2, &json!({ "composite": "in" })).is_some());
    assert!(out_of_frozen_range(2, &json!({ "opacity": 1.01 })).is_some());

    let engine = kura_engine::Engine::new().unwrap();
    let reg = engine
        .registry()
        .all()
        .into_iter()
        .find(|r| r.id() == "layer.blend" && r.version() == 2)
        .unwrap();
    let examples = reg.examples().unwrap();
    assert!(examples.len() >= 20);
    for ex in examples {
        assert_eq!(out_of_frozen_range(2, &ex.params), None, "{}", ex.params);
    }
}

/// M22 の全 4 系統のシードがそれぞれ `Passed` と `Refused` の両方に届き、すべて確認を通る（M22 段 7）。
#[test]
fn m22_args_seeds_reach_every_case() {
    use std::collections::BTreeMap;

    use kura_test_support::testing::m22_args::{
        M22ArgsHead, M22Case, M22Outcome, m22_args_case, m22_args_seeds,
    };
    let mut passed: BTreeMap<M22Case, usize> = BTreeMap::new();
    let mut refused: BTreeMap<M22Case, usize> = BTreeMap::new();
    for (i, s) in m22_args_seeds().unwrap().iter().enumerate() {
        let case = M22ArgsHead::read(s).case();
        let got = m22_args_case(s).unwrap_or_else(|e| panic!("シード {i}（{}）：{e}", case.name()));
        match got {
            M22Outcome::Passed => *passed.entry(case).or_insert(0) += 1,
            M22Outcome::Refused => *refused.entry(case).or_insert(0) += 1,
        }
    }
    for &case in &M22Case::ALL {
        let p = passed.get(&case).copied().unwrap_or(0);
        let r = refused.get(&case).copied().unwrap_or(0);
        assert!(p > 0, "{} のシードが Passed に届いていません", case.name());
        assert!(r > 0, "{} のシードが Refused に届いていません", case.name());
    }

    // 回帰（C2）：生バイト列が JSON 構文インジェクションや重複キーを含んでも偽陽性パニックしない
    for payload in [
        br#"{},"enabled":false"#.as_slice(),
        br#"{"name":"a","name":"b"}"#.as_slice(),
    ] {
        let mut raw = vec![
            M22Case::NodeMetaSession.code(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        ];
        raw.extend_from_slice(payload);
        let got = m22_args_case(&raw)
            .unwrap_or_else(|e| panic!("NodeMeta インジェクション回帰が失敗: {e}"));
        assert_eq!(got, M22Outcome::Refused);
    }
}

/// `psd_layers` のシードが `Parsed` と `Refused` の両方に届き、すべてのシードが確認を通る（M22 段 7）。
#[test]
fn psd_layers_seeds_reach_parsed_and_refused() {
    use kura_test_support::testing::psd_layers_fuzz::{
        PsdFuzzOutcome, psd_layers_case, psd_layers_seeds,
    };
    let mut parsed = 0usize;
    let mut refused = 0usize;
    for (i, s) in psd_layers_seeds().iter().enumerate() {
        let got = psd_layers_case(s).unwrap_or_else(|e| panic!("psd_layers シード {i}：{e}"));
        match got {
            PsdFuzzOutcome::Parsed => parsed += 1,
            PsdFuzzOutcome::Refused => refused += 1,
        }
    }
    assert!(
        parsed >= 8,
        "psd_layers Parsed シードが不足しています: {parsed}"
    );
    assert!(
        refused >= 1,
        "psd_layers Refused シード（66 段入れ子等）が届いていません"
    );
}

/// document・doc_parts・recipe の M22 スキーマ 5 種がそれぞれの対象の確認を通る（M22 段 7）。
#[test]
fn m22_seeds_pass_their_targets() {
    let all = targets();
    let get = |name: &str| {
        all.iter()
            .find(|(t, _)| *t == name)
            .map(|(_, s)| s.clone())
            .unwrap()
    };
    let m22_docs: Vec<Vec<u8>> = get("document")
        .into_iter()
        .filter(|s| {
            let text = String::from_utf8_lossy(s);
            text.contains("\"meta\":")
                && !text.contains("\"selectionTransform\"")
                && !text.contains("\"text.render\"")
                && !text.contains("\"shape.render\"")
        })
        .collect();
    assert_eq!(m22_docs.len(), 3);
    for s in &m22_docs {
        fuzz_document(s).unwrap();
    }
    let m22_recipes: Vec<Vec<u8>> = recipe_seeds()
        .into_iter()
        .filter(|s| {
            let text = String::from_utf8_lossy(s);
            text.contains("\"meta\":")
                && !text.contains("\"selectionTransform\"")
                && !text.contains("\"text.render\"")
                && !text.contains("\"shape.render\"")
        })
        .collect();
    assert_eq!(m22_recipes.len(), 1);
    for s in &m22_recipes {
        fuzz_recipe(s).unwrap();
    }
    for s in get("doc_parts") {
        fuzz_doc_parts(&s).unwrap();
    }
}

/// M23 段 7：`document`・`doc_parts` 用の `paint.actions` v2 種文書 2 本（柔らかいブラシ＋グラデーション、修正 6 種＋修復）。
fn m23_seed_docs() -> [Graph; 2] {
    use kura_engine::geom::{FIXED_SCALE, IPoint};
    use kura_engine::paint::{
        BlurSharpenKind, BrushShape, DodgeBurnKind, FixedPointList, GradientKind, GradientStop,
        HealMode, PaintAction, PaintColor, RetouchKind, SoftBlendMode, SoftBrush, SoftTool,
        SpongeMode, ToneRange,
    };
    let pts = FixedPointList(vec![
        IPoint {
            x: 2 * FIXED_SCALE,
            y: 2 * FIXED_SCALE,
        },
        IPoint {
            x: 10 * FIXED_SCALE,
            y: 8 * FIXED_SCALE,
        },
    ]);
    let mut g1 = Graph::new_single();
    g1.push_linear(
        "paint.actions",
        2,
        json!({
            "actions": [
                PaintAction::SoftStroke {
                    tool: SoftTool::Brush,
                    color: Some(PaintColor::Rgba([220, 80, 40, 220])),
                    blend: SoftBlendMode::Multiply,
                    brush: SoftBrush {
                        shape: BrushShape::Circle,
                        size: 8,
                        hardness: 50,
                        spacing: 15,
                    },
                    flow: 60,
                    opacity: 80,
                    frame: 0,
                    points: pts.clone(),
                },
                PaintAction::Gradient {
                    kind: GradientKind::Angular,
                    start: IPoint { x: 4 * FIXED_SCALE, y: 4 * FIXED_SCALE },
                    end: IPoint { x: 12 * FIXED_SCALE, y: 4 * FIXED_SCALE },
                    stops: vec![
                        GradientStop { pos: 0, color: [10, 20, 30, 255] },
                        GradientStop { pos: 32_768, color: [200, 120, 60, 200] },
                        GradientStop { pos: 65_535, color: [240, 240, 240, 255] },
                    ],
                    opacity: 75,
                    blend: SoftBlendMode::Overlay,
                    dither: true,
                    frame: 0,
                },
            ]
        }),
        0,
    )
    .unwrap();

    let mut g2 = Graph::new_single();
    let br = SoftBrush {
        shape: BrushShape::Circle,
        size: 6,
        hardness: 50,
        spacing: 25,
    };
    g2.push_linear(
        "paint.actions",
        2,
        json!({
            "actions": [
                PaintAction::Retouch {
                    kind: RetouchKind::Smudge { strength: 60 },
                    brush: br,
                    points: pts.clone(),
                    carry_rem: 0,
                    skip_first: false,
                    prev_dab: None,
                    frame: 0,
                },
                PaintAction::Retouch {
                    kind: RetouchKind::DodgeBurn {
                        kind: DodgeBurnKind::Dodge,
                        range: ToneRange::Midtones,
                        exposure: 40,
                    },
                    brush: br,
                    points: pts.clone(),
                    carry_rem: 0,
                    skip_first: false,
                    prev_dab: None,
                    frame: 0,
                },
                PaintAction::Retouch {
                    kind: RetouchKind::Sponge {
                        mode: SpongeMode::Saturate,
                        flow: 50,
                    },
                    brush: br,
                    points: pts.clone(),
                    carry_rem: 0,
                    skip_first: false,
                    prev_dab: None,
                    frame: 0,
                },
                PaintAction::Retouch {
                    kind: RetouchKind::BlurSharpen {
                        kind: BlurSharpenKind::Blur,
                        strength: 50,
                    },
                    brush: br,
                    points: pts.clone(),
                    carry_rem: 0,
                    skip_first: false,
                    prev_dab: None,
                    frame: 0,
                },
                PaintAction::Retouch {
                    kind: RetouchKind::Heal { mode: HealMode::Spot },
                    brush: br,
                    points: pts,
                    carry_rem: 0,
                    skip_first: false,
                    prev_dab: None,
                    frame: 0,
                },
            ]
        }),
        0,
    )
    .unwrap();

    [g1, g2]
}

/// M23 段 7：`recipe` 用の `paint.actions` v2 レシピグラフ。
fn m23_recipe_graph() -> Graph {
    use kura_engine::geom::{FIXED_SCALE, IPoint};
    use kura_engine::paint::{
        BrushShape, FixedPointList, GradientKind, GradientStop, PaintAction, PaintColor,
        SoftBlendMode, SoftBrush, SoftTool,
    };
    let mut g = Graph::new_single();
    g.push_linear(
        "paint.actions",
        2,
        json!({
            "actions": [
                PaintAction::Gradient {
                    kind: GradientKind::Linear,
                    start: IPoint { x: 0, y: 0 },
                    end: IPoint { x: 16 * FIXED_SCALE, y: 16 * FIXED_SCALE },
                    stops: vec![
                        GradientStop { pos: 0, color: [0, 0, 0, 120] },
                        GradientStop { pos: 65_535, color: [255, 255, 255, 120] },
                    ],
                    opacity: 50,
                    blend: SoftBlendMode::Overlay,
                    dither: true,
                    frame: 0,
                },
                PaintAction::SoftStroke {
                    tool: SoftTool::Brush,
                    color: Some(PaintColor::Rgba([240, 200, 100, 180])),
                    blend: SoftBlendMode::Screen,
                    brush: SoftBrush {
                        shape: BrushShape::Circle,
                        size: 6,
                        hardness: 40,
                        spacing: 20,
                    },
                    flow: 60,
                    opacity: 70,
                    frame: 0,
                    points: FixedPointList(vec![
                        IPoint { x: 2 * FIXED_SCALE, y: 2 * FIXED_SCALE },
                        IPoint { x: 8 * FIXED_SCALE, y: 6 * FIXED_SCALE },
                    ]),
                },
            ]
        }),
        0,
    )
    .unwrap();
    g
}

/// `m23_args` の凍結範囲判定（`out_of_frozen_range`）が v1/v2・柔らかいブラシ／消しゴム・グラデーション・修正 6 種を
/// 正しく判定することを検証する（M23 段 7）。
#[test]
fn m23_args_frozen_range_sees_each_kind() {
    use kura_engine::geom::{FIXED_SCALE, IPoint};
    use kura_engine::paint::{FixedPointList, PaintAction};
    use kura_test_support::testing::m23_args::out_of_frozen_range;

    let pts = serde_json::to_value(FixedPointList(vec![IPoint {
        x: FIXED_SCALE,
        y: FIXED_SCALE,
    }]))
    .unwrap();

    // 正常 SoftStroke（Rgba8）
    let ok_soft = json!({
        "actions": [{
            "type": "softStroke",
            "tool": "brush",
            "color": { "rgba": [10, 20, 30, 255] },
            "blend": "normal",
            "brush": { "shape": "circle", "size": 16, "hardness": 50, "spacing": 15 },
            "flow": 60,
            "opacity": 80,
            "frame": 0,
            "points": pts,
        }]
    });
    assert!(out_of_frozen_range(2, PixelFormat::Rgba8, &ok_soft).is_none());
    // 整数相当の JSON 浮動小数表記（例：8.0）も正規化後の整数と同等に判定する（ファズ回帰）
    let mut ok_soft_float_int = ok_soft.clone();
    ok_soft_float_int["actions"][0]["opacity"] = json!(8.0);
    assert!(out_of_frozen_range(2, PixelFormat::Rgba8, &ok_soft_float_int).is_none());
    // v1 で SoftStroke は拒否
    assert!(out_of_frozen_range(1, PixelFormat::Rgba8, &ok_soft).is_some());
    // Indexed8 / Gray8 有彩色は拒否
    assert!(out_of_frozen_range(2, PixelFormat::Indexed8, &ok_soft).is_some());
    assert!(out_of_frozen_range(2, PixelFormat::Gray8, &ok_soft).is_some());

    // 柔らかい消しゴム：Rgb8 不透明は拒否、Rgba8 normal+null は受理
    let eraser = json!({
        "actions": [{
            "type": "softStroke",
            "tool": "eraser",
            "color": null,
            "blend": "normal",
            "brush": { "shape": "circle", "size": 8, "hardness": 50, "spacing": 15 },
            "flow": 50,
            "opacity": 100,
            "frame": 0,
            "points": pts,
        }]
    });
    assert!(out_of_frozen_range(2, PixelFormat::Rgba8, &eraser).is_none());
    assert!(out_of_frozen_range(2, PixelFormat::Rgb8, &eraser).is_some());

    // Gradient：逆順ストップ・1 ストップ・Indexed8 は拒否
    let bad_grad = json!({
        "actions": [{
            "type": "gradient",
            "kind": "linear",
            "start": { "x": 0, "y": 0 },
            "end": { "x": 256, "y": 256 },
            "stops": [
                { "pos": 50000, "color": [0, 0, 0, 255] },
                { "pos": 10000, "color": [255, 255, 255, 255] },
            ],
            "opacity": 100,
            "blend": "normal",
            "dither": true,
            "frame": 0,
        }]
    });
    assert!(out_of_frozen_range(2, PixelFormat::Rgba8, &bad_grad).is_some());

    // Retouch：Heal skipFirst=true・Sponge Gray8・Smudge skipFirst=true かつ prevDab=None は拒否
    let bad_heal = json!({
        "actions": [{
            "type": "retouch",
            "kind": { "tool": "heal", "mode": { "mode": "spot" } },
            "brush": { "shape": "circle", "size": 8, "hardness": 50, "spacing": 15 },
            "points": pts,
            "carryRem": 0,
            "skipFirst": true,
            "frame": 0,
        }]
    });
    assert!(out_of_frozen_range(2, PixelFormat::Rgba8, &bad_heal).is_some());
    let sponge = json!({
        "actions": [{
            "type": "retouch",
            "kind": { "tool": "sponge", "mode": "saturate", "flow": 50 },
            "brush": { "shape": "circle", "size": 8, "hardness": 50, "spacing": 15 },
            "points": pts,
            "carryRem": 0,
            "skipFirst": false,
            "frame": 0,
        }]
    });
    assert!(out_of_frozen_range(2, PixelFormat::Rgba8, &sponge).is_none());
    assert!(out_of_frozen_range(2, PixelFormat::Gray8, &sponge).is_some());
    // Smudge skipFirst=true の prevDab 座標範囲（±2^31 * 256 の境界内は受理・+1 超過は拒否）
    let mut smudge_prev = json!({
        "actions": [{
            "type": "retouch",
            "kind": { "tool": "smudge", "strength": 50 },
            "brush": { "shape": "circle", "size": 8, "hardness": 50, "spacing": 15 },
            "points": pts,
            "carryRem": 0,
            "skipFirst": true,
            "prevDab": { "x": kura_engine::geom::FIXED_COORD_LIMIT, "y": 0 },
            "frame": 0,
        }]
    });
    assert!(out_of_frozen_range(2, PixelFormat::Rgba8, &smudge_prev).is_none());
    smudge_prev["actions"][0]["prevDab"]["x"] = json!(kura_engine::geom::FIXED_COORD_LIMIT + 1);
    assert!(out_of_frozen_range(2, PixelFormat::Rgba8, &smudge_prev).is_some());
    assert!(out_of_frozen_range(2, PixelFormat::Rgba8, &json!(123)).is_some());
    let _ = std::mem::size_of::<PaintAction>();
}

/// M23 の全 5 系統のシードがそれぞれ `Passed` と `Refused` の両方に届き、生 JSON インジェクションでも偽陽性パニックしない（M23 段 7）。
#[test]
fn m23_args_seeds_reach_every_case() {
    use std::collections::BTreeMap;

    use kura_test_support::testing::m23_args::{
        M23ArgsHead, M23Case, M23Outcome, m23_args_case, m23_args_seeds,
    };
    let mut passed: BTreeMap<M23Case, usize> = BTreeMap::new();
    let mut refused: BTreeMap<M23Case, usize> = BTreeMap::new();
    for (i, s) in m23_args_seeds().unwrap().iter().enumerate() {
        let case = M23ArgsHead::read(s).case();
        let got = m23_args_case(s).unwrap_or_else(|e| panic!("シード {i}（{}）：{e}", case.name()));
        match got {
            M23Outcome::Passed => *passed.entry(case).or_insert(0) += 1,
            M23Outcome::Refused => *refused.entry(case).or_insert(0) += 1,
        }
    }
    for &case in &M23Case::ALL {
        let p = passed.get(&case).copied().unwrap_or(0);
        let r = refused.get(&case).copied().unwrap_or(0);
        assert!(p > 0, "{} のシードが Passed に届いていません", case.name());
        assert!(r > 0, "{} のシードが Refused に届いていません", case.name());
    }

    // 生 JSON 構文インジェクション・未知キーでも偽陽性パニックせず Refused になる
    for case in [
        M23Case::SoftStroke,
        M23Case::Gradient,
        M23Case::Retouch,
        M23Case::MigrateV1,
    ] {
        for payload in [
            br#"{},"enabled":false"#.as_slice(),
            br#"{"actions":[{"type":"softStroke","unknown":1}]}"#.as_slice(),
            br#"{"actions":[{"type":"retouch","kind":{"tool":"heal","mode":{"mode":"spot","extra":1}}}]}"#.as_slice(),
        ] {
            let mut raw = M23ArgsHead {
                case: case.code(),
                fmt: 1,
                w: 8,
                h: 8,
                ..M23ArgsHead::default()
            }
            .bytes()
            .to_vec();
            raw.extend_from_slice(payload);
            let got = m23_args_case(&raw)
                .unwrap_or_else(|e| panic!("{} 生 JSON インジェクション回帰失敗: {e}", case.name()));
            assert_eq!(got, M23Outcome::Refused);
        }
    }
}

/// `document`・`doc_parts`・`recipe` の M23 `paint.actions` v2 種がそれぞれの対象の確認を通る（M23 段 7）。
#[test]
fn m23_seeds_pass_their_targets() {
    let all = targets();
    let get = |name: &str| {
        all.iter()
            .find(|(t, _)| *t == name)
            .map(|(_, s)| s.clone())
            .unwrap()
    };
    let m23_docs: Vec<Vec<u8>> = get("document")
        .into_iter()
        .filter(|s| {
            let txt = String::from_utf8_lossy(s);
            txt.contains("\"softStroke\"") || txt.contains("\"retouch\"")
        })
        .collect();
    assert_eq!(m23_docs.len(), 2);
    for s in &m23_docs {
        fuzz_document(s).unwrap();
    }
    let m23_recipes: Vec<Vec<u8>> = recipe_seeds()
        .into_iter()
        .filter(|s| String::from_utf8_lossy(s).contains("\"softStroke\""))
        .collect();
    assert_eq!(m23_recipes.len(), 1);
    for s in &m23_recipes {
        fuzz_recipe(s).unwrap();
    }
    for s in get("doc_parts") {
        fuzz_doc_parts(&s).unwrap();
    }
}

/// M24 段 7：`document`・`doc_parts` 用の変形 4 操作＋選択範囲内変形（外殻 `mix` `SelectionTransform`）シード 2 本。
fn m24_seed_docs() -> [Graph; 2] {
    use kura_engine::doc::{InputId, LayerRole, Node, NodeId, NodeMeta, PortRef};
    use kura_engine::geom::{FIXED_SCALE, IPoint};
    use kura_engine::ops::image::liquify::{LiquifyStroke, LiquifyTool};
    use kura_engine::ops::image::warp::{WarpPreset, warp_preset_grid};
    use kura_engine::paint::FixedPointList;

    // 1. 遠近の補正（sliders）＋自由変形（expand）＋ワープ（3×3）
    let mut g1 = Graph::new_single();
    g1.push_linear(
        "image.perspective",
        1,
        json!({
            "mode": "sliders",
            "vertical": 12.0,
            "horizontal": -8.0,
            "aspect": 4.0,
            "quad": [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
            "canvas": "crop",
            "filter": "lanczos3"
        }),
        0,
    )
    .unwrap();
    g1.push_linear(
        "image.transform",
        1,
        json!({
            "corners": [[-0.04, 0.02], [1.03, -0.02], [0.98, 1.03], [0.02, 0.98]],
            "canvas": "expand",
            "outside": "transparent",
            "filter": "lanczos3"
        }),
        0,
    )
    .unwrap();
    g1.push_linear(
        "image.warp",
        1,
        json!({
            "cols": 3,
            "rows": 3,
            "points": warp_preset_grid(WarpPreset::Wave, 3, 3, 0.35),
            "canvas": "keep",
            "outside": "transparent",
            "filter": "lanczos3"
        }),
        0,
    )
    .unwrap();

    // 2. ゆがみ（push + reconstruct）＋選択範囲内変形 1 単位ダイヤモンド（外殻 mix role=SelectionTransform）
    let mut g2 = Graph::new_single();
    let add = |g: &mut Graph,
               op: &str,
               v: u16,
               params: serde_json::Value,
               inputs: Vec<PortRef>,
               meta: Option<NodeMeta>| {
        let id = NodeId(g.next_id);
        g.next_id += 1;
        g.nodes.push(Node {
            id,
            op: op.into(),
            v,
            params,
            inputs,
            seed: 0,
            enabled: true,
            meta,
        });
        id
    };
    let fp = |x: i64, y: i64| IPoint {
        x: x * FIXED_SCALE,
        y: y * FIXED_SCALE,
    };
    let liq = add(
        &mut g2,
        "image.liquify",
        1,
        json!({
            "strokes": [
                LiquifyStroke {
                    tool: LiquifyTool::Push,
                    size: 12,
                    hardness: 50,
                    strength: 75,
                    spacing: 15,
                    points: FixedPointList(vec![fp(2, 2), fp(10, 6)]),
                    carry_rem: 0,
                    skip_first: false,
                    prev_dab: None,
                },
                LiquifyStroke {
                    tool: LiquifyTool::Reconstruct,
                    size: 10,
                    hardness: 40,
                    strength: 50,
                    spacing: 15,
                    points: FixedPointList(vec![fp(4, 3), fp(8, 5)]),
                    carry_rem: 0,
                    skip_first: false,
                    prev_dab: None,
                },
            ],
            "filter": "lanczos3",
            "edge": "clamp"
        }),
        vec![PortRef::Input { id: InputId(0) }],
        None,
    );
    let prev = PortRef::Node { id: liq };
    let m_id = add(
        &mut g2,
        "mask.color_range",
        1,
        json!({ "color": [120, 140, 160], "tolerance": 40, "softness": 8, "format": "gray8" }),
        vec![prev],
        None,
    );
    let m_inv = add(
        &mut g2,
        "mask.refine",
        1,
        json!({ "morph": 0, "feather": 0.0, "invert": true }),
        vec![PortRef::Node { id: m_id }],
        None,
    );
    let e_id = add(
        &mut g2,
        "mask.erase",
        1,
        json!({ "opacity": 1.0 }),
        vec![prev, PortRef::Node { id: m_id }],
        None,
    );
    let c_id = add(
        &mut g2,
        "mask.erase",
        1,
        json!({ "opacity": 1.0 }),
        vec![prev, PortRef::Node { id: m_inv }],
        None,
    );
    let t_id = add(
        &mut g2,
        "image.transform",
        1,
        json!({
            "corners": [[0.03, 0.02], [0.97, 0.04], [0.95, 0.98], [0.02, 0.96]],
            "canvas": "keep",
            "outside": "transparent",
            "filter": "lanczos3"
        }),
        vec![PortRef::Node { id: c_id }],
        None,
    );
    let f_id = add(
        &mut g2,
        "layer.blend",
        2,
        json!({ "mode": "normal", "composite": "over", "opacity": 1.0, "offset": { "x": 0, "y": 0 } }),
        vec![PortRef::Node { id: e_id }, PortRef::Node { id: t_id }],
        None,
    );
    let out_id = add(
        &mut g2,
        "layer.blend",
        2,
        json!({ "mode": "normal", "composite": "mix", "opacity": 1.0, "offset": { "x": 0, "y": 0 } }),
        vec![prev, PortRef::Node { id: f_id }],
        Some(NodeMeta {
            name: None,
            locked: false,
            role: Some(LayerRole::SelectionTransform),
        }),
    );
    g2.outputs[0].from = PortRef::Node { id: out_id };
    [g1, g2]
}

/// M24 段 7：`recipe` 用の変形 4 操作＋選択範囲内変形（外殻 `mix` `SelectionTransform`）レシピグラフ。
fn m24_recipe_graph() -> Graph {
    let [mut g1, g2] = m24_seed_docs();
    let base_ref = g1.outputs[0].from;
    let offset = g1.next_id - 1;
    let remap = |p: kura_engine::doc::PortRef| match p {
        kura_engine::doc::PortRef::Input { .. } => base_ref,
        kura_engine::doc::PortRef::Node { id } => kura_engine::doc::PortRef::Node {
            id: kura_engine::doc::NodeId(id.0 + offset),
        },
    };
    for mut n in g2.nodes {
        n.id = kura_engine::doc::NodeId(n.id.0 + offset);
        n.inputs = n.inputs.into_iter().map(remap).collect();
        g1.nodes.push(n);
    }
    g1.outputs[0].from = remap(g2.outputs[0].from);
    g1.next_id = g2.next_id + offset;
    g1
}

/// `m24_args` の凍結範囲判定（`out_of_frozen_range`）が変形 4 操作・無効化ノード・浮動小数整数 `8.0`・
/// `prevDab` 座標範囲・隠し引数（`previewBounds`/`previewLevel`/`scaleLevel`/`size`）を正しく判定する（M24 段 7）。
#[test]
fn m24_args_frozen_range_sees_each_op() {
    use kura_engine::geom::{FIXED_COORD_LIMIT, FIXED_SCALE, IPoint};
    use kura_engine::paint::FixedPointList;
    use kura_test_support::testing::m24_args::{FUZZ_MAX_DIM, out_of_frozen_range};

    // 1. image.transform
    let ok_tx = json!({
        "corners": [[-0.05, 0.02], [1.04, -0.01], [0.98, 1.03], [0.01, 0.97]],
        "canvas": "expand",
        "outside": "transparent",
        "filter": "lanczos3",
        "previewBounds": { "x": -4.0, "y": 0.0, "w": 16.0, "h": 12.0 }
    });
    assert!(
        out_of_frozen_range("image.transform", PixelFormat::Rgba8, FUZZ_MAX_DIM, &ok_tx).is_none()
    );
    // outside=mask は Gray8/Gray16 専用
    let mask_tx = json!({ "outside": "mask" });
    assert!(
        out_of_frozen_range(
            "image.transform",
            PixelFormat::Gray8,
            FUZZ_MAX_DIM,
            &mask_tx
        )
        .is_none()
    );
    assert!(
        out_of_frozen_range(
            "image.transform",
            PixelFormat::Rgba8,
            FUZZ_MAX_DIM,
            &mask_tx
        )
        .is_some()
    );
    // 凹四角形・previewBounds.w=0 は拒否
    assert!(
        out_of_frozen_range(
            "image.transform",
            PixelFormat::Rgba8,
            FUZZ_MAX_DIM,
            &json!({
                "corners": [[0.0, 0.0], [1.0, 0.0], [0.2, 0.2], [0.0, 1.0]]
            })
        )
        .is_some()
    );
    assert!(
        out_of_frozen_range(
            "image.transform",
            PixelFormat::Rgba8,
            FUZZ_MAX_DIM,
            &json!({
                "previewBounds": { "x": 0, "y": 0, "w": 0, "h": 8 }
            })
        )
        .is_some()
    );

    // 2. image.perspective（浮動小数整数 size + 範囲外 vertical）
    let ok_persp = json!({
        "mode": "sliders",
        "vertical": 20.0,
        "horizontal": -15.0,
        "aspect": 5.0,
        "size": { "w": 16.0, "h": 12.0 }
    });
    assert!(
        out_of_frozen_range(
            "image.perspective",
            PixelFormat::Rgb8,
            FUZZ_MAX_DIM,
            &ok_persp
        )
        .is_none()
    );
    assert!(
        out_of_frozen_range(
            "image.perspective",
            PixelFormat::Rgb8,
            FUZZ_MAX_DIM,
            &json!({
                "vertical": 100.5
            })
        )
        .is_some()
    );
    assert!(
        out_of_frozen_range(
            "image.perspective",
            PixelFormat::Rgb8,
            FUZZ_MAX_DIM,
            &json!({
                "size": { "w": FUZZ_MAX_DIM + 1, "h": 8 }
            })
        )
        .is_some()
    );

    // 3. image.warp（浮動小数整数 cols=8.0, previewLevel=2.0 + 超過 previewLevel=4）
    let mut pts8 = Vec::with_capacity(81);
    for r in 0..=8 {
        for c in 0..=8 {
            pts8.push([c as f64 / 8.0, r as f64 / 8.0]);
        }
    }
    let ok_warp = json!({
        "cols": 8.0,
        "rows": 8.0,
        "points": pts8,
        "canvas": "keep",
        "outside": "mask",
        "filter": "bilinear",
        "previewLevel": 2.0
    });
    assert!(
        out_of_frozen_range("image.warp", PixelFormat::Gray16, FUZZ_MAX_DIM, &ok_warp).is_none()
    );
    assert!(
        out_of_frozen_range("image.warp", PixelFormat::Rgba8, FUZZ_MAX_DIM, &ok_warp).is_some()
    );
    assert!(
        out_of_frozen_range(
            "image.warp",
            PixelFormat::Gray16,
            FUZZ_MAX_DIM,
            &json!({
                "previewLevel": 4
            })
        )
        .is_some()
    );

    // 4. image.liquify（prevDab 境界 ±FIXED_COORD_LIMIT・浮動小数整数 scaleLevel=2.0・push skipFirst）
    let pts = FixedPointList(vec![IPoint {
        x: FIXED_SCALE,
        y: FIXED_SCALE,
    }])
    .pack();
    let mut ok_liq = json!({
        "strokes": [{
            "tool": "push",
            "size": 16.0,
            "hardness": 50.0,
            "strength": 80.0,
            "spacing": 15.0,
            "points": pts,
            "carryRem": 10.0,
            "skipFirst": true,
            "prevDab": { "x": FIXED_COORD_LIMIT, "y": -FIXED_COORD_LIMIT }
        }],
        "scaleLevel": 2.0
    });
    assert!(
        out_of_frozen_range("image.liquify", PixelFormat::Rgba8, FUZZ_MAX_DIM, &ok_liq).is_none()
    );
    ok_liq["strokes"][0]["prevDab"]["x"] = json!(FIXED_COORD_LIMIT + 1);
    assert!(
        out_of_frozen_range("image.liquify", PixelFormat::Rgba8, FUZZ_MAX_DIM, &ok_liq).is_some()
    );
    assert!(
        out_of_frozen_range(
            "image.liquify",
            PixelFormat::Rgba8,
            FUZZ_MAX_DIM,
            &json!({
                "scaleLevel": 4
            })
        )
        .is_some()
    );
}

/// M24 の全 5 系統のシードがそれぞれ `Passed` と `Refused` の両方に届き、生 JSON インジェクションでも偽陽性パニックしない（M24 段 7）。
#[test]
fn m24_args_seeds_reach_every_case() {
    use std::collections::BTreeMap;

    use kura_test_support::testing::m24_args::{
        M24ArgsHead, M24Case, M24Outcome, m24_args_case, m24_args_seeds,
    };
    let mut passed: BTreeMap<M24Case, usize> = BTreeMap::new();
    let mut refused: BTreeMap<M24Case, usize> = BTreeMap::new();
    for (i, s) in m24_args_seeds().unwrap().iter().enumerate() {
        let case = M24ArgsHead::read(s).case();
        let got = m24_args_case(s).unwrap_or_else(|e| panic!("シード {i}（{}）：{e}", case.name()));
        match got {
            M24Outcome::Passed => *passed.entry(case).or_insert(0) += 1,
            M24Outcome::Refused => *refused.entry(case).or_insert(0) += 1,
        }
    }
    for &case in &M24Case::ALL {
        let p = passed.get(&case).copied().unwrap_or(0);
        let r = refused.get(&case).copied().unwrap_or(0);
        assert!(p > 0, "{} のシードが Passed に届いていません", case.name());
        assert!(r > 0, "{} のシードが Refused に届いていません", case.name());
    }

    // 生 JSON 構文インジェクション・未知キーでも偽陽性パニックせず Refused になる
    for case in M24Case::ALL {
        for payload in [
            br#"{},"enabled":false"#.as_slice(),
            br#"{"unknownKey":1}"#.as_slice(),
            br#"{"strokes":[{"tool":"push","size":16,"hardness":50,"strength":50,"points":"AAA","unknown":1}]}"#.as_slice(),
        ] {
            let mut raw = M24ArgsHead {
                case: case.code(),
                fmt: 1,
                w: 8,
                h: 8,
                aux0: 1,
                ..M24ArgsHead::default()
            }
            .bytes()
            .to_vec();
            raw.extend_from_slice(payload);
            let got = m24_args_case(&raw)
                .unwrap_or_else(|e| panic!("{} 生 JSON インジェクション回帰失敗: {e}", case.name()));
            assert_eq!(got, M24Outcome::Refused);
        }
    }
}

/// M24 変形 4 操作＋複数タイル（`260×260`）＋`SelectionTransform` が 1 / 4 / 8 スレッドで 1 ビット一致する（M24 段 7）。
#[test]
fn m24_args_seeds_pass_multithread_determinism() {
    use std::collections::BTreeMap;

    use kura_engine::Digest;
    use kura_engine::doc::InputId;
    use kura_engine::render::{Engine, InputValue};

    let engine = Engine::new().unwrap();
    let img = InputGen::Photo {
        w: 260,
        h: 260,
        seed: 2424,
    }
    .generate()
    .unwrap();
    let shapes = BTreeMap::from([(InputId(0), img.shape())]);
    let inputs = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: img,
            source: Digest([0x24; 32]),
        },
    )]);

    let [g1, g2] = m24_seed_docs();
    let p1 = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .unwrap();
    let p4 = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .unwrap();
    let p8 = rayon::ThreadPoolBuilder::new()
        .num_threads(8)
        .build()
        .unwrap();

    for (name, g) in [("m24_transform_warp", &g1), ("m24_liquify_sel", &g2)] {
        let plan = engine.compile(g, &shapes).unwrap();
        let d1 = p1.install(|| {
            engine.render(&plan, &inputs, &NoMonitor).unwrap().outputs[0]
                .value
                .digest()
                .unwrap()
        });
        let d4 = p4.install(|| {
            engine.render(&plan, &inputs, &NoMonitor).unwrap().outputs[0]
                .value
                .digest()
                .unwrap()
        });
        let d8 = p8.install(|| {
            engine.render(&plan, &inputs, &NoMonitor).unwrap().outputs[0]
                .value
                .digest()
                .unwrap()
        });
        assert_eq!(d1, d4, "{name}: 1T != 4T");
        assert_eq!(d1, d8, "{name}: 1T != 8T");
    }
}

/// `document`・`doc_parts`・`recipe` の M24 変形 4 操作＋`SelectionTransform` シードがそれぞれの対象の確認を通る（M24 段 7）。
#[test]
fn m24_seeds_pass_their_targets() {
    let all = targets();
    let get = |name: &str| {
        all.iter()
            .find(|(t, _)| *t == name)
            .map(|(_, s)| s.clone())
            .unwrap()
    };
    let m24_docs: Vec<Vec<u8>> = get("document")
        .into_iter()
        .filter(|s| {
            let txt = String::from_utf8_lossy(s);
            txt.contains("\"image.warp\"") || txt.contains("\"selectionTransform\"")
        })
        .collect();
    assert_eq!(m24_docs.len(), 2);
    for s in &m24_docs {
        fuzz_document(s).unwrap();
    }
    let m24_recipes: Vec<Vec<u8>> = recipe_seeds()
        .into_iter()
        .filter(|s| {
            let txt = String::from_utf8_lossy(s);
            txt.contains("\"image.liquify\"") && txt.contains("\"selectionTransform\"")
        })
        .collect();
    assert_eq!(m24_recipes.len(), 1);
    for s in &m24_recipes {
        fuzz_recipe(s).unwrap();
    }
    for s in get("doc_parts") {
        fuzz_doc_parts(&s).unwrap();
    }
}

/// M25 段 7：`document`・`doc_parts`・`recipe` 用の文字・図形・レイヤー効果文書 2 種を組み立てる。
fn m25_seed_docs() -> [Graph; 2] {
    use kura_engine::Digest;
    use kura_engine::doc::{
        InputId, InputRole, InputSlot, LayerRole, Node, NodeId, NodeMeta, PortRef,
    };

    let add = |g: &mut Graph,
               op: &str,
               v: u16,
               params: serde_json::Value,
               inputs: Vec<PortRef>,
               role: Option<LayerRole>|
     -> NodeId {
        let id = NodeId(g.next_id);
        g.next_id += 1;
        g.nodes.push(Node {
            id,
            op: op.into(),
            v,
            params,
            inputs,
            seed: u64::from(id.0),
            enabled: true,
            meta: role.map(|r| NodeMeta {
                name: None,
                locked: false,
                role: Some(r),
            }),
        });
        id
    };

    // 1. スキーマ 6 固定フォント入力付き文字レイヤー＋4 種レイヤー効果文書
    let mut g1 = Graph::new_single();
    g1.inputs.push(InputSlot {
        id: InputId(1),
        role: InputRole::Fixed {
            hash: Digest([0x51; 32]),
        },
        decode: Default::default(),
    });
    g1.inputs.push(InputSlot {
        id: InputId(2),
        role: InputRole::Fixed {
            hash: Digest([0x52; 32]),
        },
        decode: Default::default(),
    });
    let t1 = add(
        &mut g1,
        "text.render",
        1,
        json!({
            "text": "日本語 Kura 2026 ★αβγ",
            "fontSize": 24.0,
            "writingMode": "horizontal",
            "layout": "box",
            "boxExtent": 160.0,
            "fallbackFaceIndices": [0],
            "variations": [{ "tag": "wght", "value": 700.0 }],
            "fill": { "kind": "solid", "color": [255, 240, 200, 255] },
            "stroke": { "color": [20, 24, 36, 255], "width": 2.0, "join": "round" }
        }),
        vec![
            PortRef::Input { id: InputId(1) },
            PortRef::Input { id: InputId(2) },
        ],
        Some(LayerRole::Text),
    );
    let fx1 = add(
        &mut g1,
        "layer.effects",
        1,
        json!({
            "stroke": { "enabled": true, "position": "outside", "width": 2, "color": [240, 248, 255, 255], "opacity": 95 },
            "dropShadow": { "enabled": true, "offsetX": 3, "offsetY": 4, "blur": 4, "spread": 1, "color": [8, 12, 20, 255], "opacity": 80 },
            "outerGlow": { "enabled": true, "blur": 4, "spread": 1, "color": [72, 196, 255, 255], "opacity": 70 },
            "innerGlow": { "enabled": true, "blur": 3, "choke": 1, "color": [255, 236, 140, 255], "opacity": 65 }
        }),
        vec![PortRef::Node { id: t1 }],
        None,
    );
    let b1 = add(
        &mut g1,
        "layer.blend",
        2,
        json!({ "mode": "normal", "composite": "over", "opacity": 1.0, "offset": { "x": 10, "y": 10 } }),
        vec![PortRef::Input { id: InputId(0) }, PortRef::Node { id: fx1 }],
        None,
    );
    g1.outputs[0].from = PortRef::Node { id: b1 };

    // 2. スキーマ 6 図形＋3 次ベジェ複合パス＋4 種レイヤー効果（recipe 互換・単一主入力）
    let mut g2 = Graph::new_single();
    let s1 = add(
        &mut g2,
        "shape.render",
        1,
        json!({
            "shape": { "kind": "roundedRect", "width": 48.0, "height": 32.0, "radius": 6.0 },
            "fill": {
                "kind": "linearGradient",
                "start": [0.0, 0.0],
                "end": [1.0, 1.0],
                "stops": [
                    { "offset": 0.0, "color": [250, 200, 80, 240] },
                    { "offset": 1.0, "color": [210, 70, 130, 240] }
                ]
            },
            "stroke": { "color": [248, 248, 255, 255], "width": 2.0, "align": "outside" }
        }),
        vec![],
        Some(LayerRole::Shape),
    );
    let fx2 = add(
        &mut g2,
        "layer.effects",
        1,
        json!({
            "stroke": { "enabled": true, "position": "outside", "width": 2, "color": [24, 28, 42, 255], "opacity": 95 },
            "dropShadow": { "enabled": true, "offsetX": 3, "offsetY": 4, "blur": 4, "spread": 1, "color": [8, 12, 20, 255], "opacity": 78 },
            "outerGlow": { "enabled": true, "blur": 4, "spread": 1, "color": [72, 196, 255, 255], "opacity": 68 },
            "innerGlow": { "enabled": true, "blur": 3, "choke": 1, "color": [255, 236, 148, 255], "opacity": 64 }
        }),
        vec![PortRef::Node { id: s1 }],
        None,
    );
    let b2 = add(
        &mut g2,
        "layer.blend",
        2,
        json!({ "mode": "normal", "composite": "over", "opacity": 1.0, "offset": { "x": 8, "y": 8 } }),
        vec![PortRef::Input { id: InputId(0) }, PortRef::Node { id: fx2 }],
        None,
    );
    let s2 = add(
        &mut g2,
        "shape.render",
        1,
        json!({
            "shape": {
                "kind": "path",
                "path": {
                    "fillRule": "evenOdd",
                    "subpaths": [
                        {
                            "closed": true,
                            "nodes": [
                                { "anchor": [16.0, 2.0], "handleOut": [8.0, 0.0] },
                                { "anchor": [30.0, 16.0], "handleIn": [0.0, -8.0] },
                                { "anchor": [16.0, 30.0] },
                                { "anchor": [2.0, 16.0] }
                            ]
                        }
                    ]
                }
            },
            "fill": { "kind": "solid", "color": [96, 210, 240, 230] },
            "stroke": { "color": [255, 244, 200, 255], "width": 2.0, "dash": [5.0, 3.0], "dashOffset": 1.0 }
        }),
        vec![],
        Some(LayerRole::Shape),
    );
    let b3 = add(
        &mut g2,
        "layer.blend",
        2,
        json!({ "mode": "normal", "composite": "over", "opacity": 1.0, "offset": { "x": 14, "y": 14 } }),
        vec![PortRef::Node { id: b2 }, PortRef::Node { id: s2 }],
        None,
    );
    g2.outputs[0].from = PortRef::Node { id: b3 };
    [g1, g2]
}

fn m25_recipe_graph() -> Graph {
    m25_seed_docs()[1].clone()
}

/// `m25_args` の独立凍結範囲判定（`out_of_frozen_range`）が `text.render`・`shape.render`・`layer.effects`
/// の有効値・範囲外・未知キー・型違いを正しく判定する（M25 段 7）。
#[test]
fn m25_args_frozen_range_sees_each_op() {
    use kura_test_support::testing::m25_args::out_of_frozen_range;

    // 1. text.render
    assert!(
        out_of_frozen_range(
            "text.render",
            &json!({
                "text": "日本語",
                "fontSize": 24,
                "layout": "box",
                "boxExtent": 120.0,
                "variations": [{ "tag": "wght", "value": 700 }],
                "scaleLevel": 2
            })
        )
        .is_none()
    );
    assert!(out_of_frozen_range("text.render", &json!({ "layout": "box" })).is_some());
    assert!(out_of_frozen_range("text.render", &json!({ "fontSize": 0.5 })).is_some());
    assert!(out_of_frozen_range("text.render", &json!({ "scaleLevel": 4 })).is_some());
    assert!(out_of_frozen_range("text.render", &json!({ "unknownKey": 1 })).is_some());
    assert!(
        out_of_frozen_range(
            "text.render",
            &json!({ "variations": [{ "tag": "wght", "value": 400 }, { "tag": "wght", "value": 700 }] })
        )
        .is_some()
    );

    // 2. shape.render
    assert!(
        out_of_frozen_range(
            "shape.render",
            &json!({
                "shape": { "kind": "star", "width": 80, "height": 80, "points": 5, "innerRatio": 0.45 },
                "fill": { "kind": "none" },
                "stroke": { "color": [10, 20, 30, 255], "width": 4.0, "align": "outside", "dash": [5.0, 2.0, 3.0], "dashOffset": -2.0 }
            })
        )
        .is_none()
    );
    assert!(
        out_of_frozen_range(
            "shape.render",
            &json!({ "fill": { "kind": "none", "extra": 1 } })
        )
        .is_some()
    );
    assert!(
        out_of_frozen_range(
            "shape.render",
            &json!({ "shape": { "kind": "polygon", "width": 40, "height": 40, "sides": 2 } })
        )
        .is_some()
    );
    assert!(
        out_of_frozen_range(
            "shape.render",
            &json!({ "stroke": { "color": [0, 0, 0, 255], "width": 2.0, "dash": [0.0, 0.0] } })
        )
        .is_some()
    );

    // 3. layer.effects
    assert!(
        out_of_frozen_range(
            "layer.effects",
            &json!({
                "stroke": { "enabled": true, "position": "outside", "width": 4, "color": [255, 255, 255, 255], "opacity": 100 },
                "dropShadow": { "enabled": true, "offsetX": -500, "offsetY": 500, "blur": 250, "spread": 100, "color": [0, 0, 0, 255], "opacity": 80 },
                "previewPad": [0, 10, 20, 4096]
            })
        )
        .is_none()
    );
    assert!(
        out_of_frozen_range(
            "layer.effects",
            &json!({ "stroke": { "enabled": true, "position": "outside", "width": 0, "color": [0, 0, 0, 255], "opacity": 100 } })
        )
        .is_some()
    );
    assert!(
        out_of_frozen_range("layer.effects", &json!({ "previewPad": [4097, 0, 0, 0] })).is_some()
    );
    assert!(out_of_frozen_range("layer.effects", &json!({ "unknown": true })).is_some());

    // 4. 整数相当浮動小数は canonical_params と整合して受理、端数あり浮動小数は拒否（R1-M1）
    assert!(
        out_of_frozen_range("text.render", &json!({ "text": "A", "faceIndex": 0.0 })).is_none()
    );
    assert!(
        out_of_frozen_range("text.render", &json!({ "text": "A", "faceIndex": 0.5 })).is_some()
    );
    assert!(
        out_of_frozen_range(
            "shape.render",
            &json!({ "shape": { "kind": "polygon", "width": 20.0, "height": 20.0, "sides": 5.0 } })
        )
        .is_none()
    );
    assert!(
        out_of_frozen_range(
            "shape.render",
            &json!({ "shape": { "kind": "polygon", "width": 20.0, "height": 20.0, "sides": 5.5 } })
        )
        .is_some()
    );
    assert!(
        out_of_frozen_range(
            "layer.effects",
            &json!({ "dropShadow": { "enabled": true, "offsetX": -2.0, "offsetY": 3.0, "blur": 4.0, "spread": 0.0, "color": [0.0, 0.0, 0.0, 255.0], "opacity": 80.0 } })
        )
        .is_none()
    );
    assert!(
        out_of_frozen_range(
            "layer.effects",
            &json!({ "dropShadow": { "enabled": true, "offsetX": -2.5, "offsetY": 3.0, "blur": 4.0, "spread": 0.0, "color": [0, 0, 0, 255], "opacity": 80 } })
        )
        .is_some()
    );
}

/// `m25_args` の全 4 系統のシードが `Passed` / `Refused` の双方に届き、生 JSON インジェクションでも偽陽性パニックしない（M25 段 7）。
#[test]
fn m25_args_seeds_reach_every_case() {
    use std::collections::BTreeMap;

    use kura_test_support::testing::m25_args::{
        M25ArgsHead, M25Case, M25Outcome, m25_args_case, m25_args_seeds,
    };
    let mut passed: BTreeMap<M25Case, usize> = BTreeMap::new();
    let mut refused: BTreeMap<M25Case, usize> = BTreeMap::new();
    for (i, s) in m25_args_seeds().unwrap().iter().enumerate() {
        let case = M25ArgsHead::read(s).case();
        let got = m25_args_case(s).unwrap_or_else(|e| panic!("シード {i}（{}）：{e}", case.name()));
        match got {
            M25Outcome::Passed => *passed.entry(case).or_insert(0) += 1,
            M25Outcome::Refused => *refused.entry(case).or_insert(0) += 1,
        }
    }
    for &case in &M25Case::ALL {
        let p = passed.get(&case).copied().unwrap_or(0);
        let r = refused.get(&case).copied().unwrap_or(0);
        assert!(p > 0, "{} のシードが Passed に届いていません", case.name());
        assert!(r > 0, "{} のシードが Refused に届いていません", case.name());
    }

    // 生 JSON 構文インジェクション・未知キーでも偽陽性パニックせず Refused になる
    for case in M25Case::ALL {
        for payload in [
            br#"{},"enabled":false"#.as_slice(),
            br#"{"unknownKey":1}"#.as_slice(),
            br#"{"fill":{"kind":"none","extra":true}}"#.as_slice(),
        ] {
            let mut raw = M25ArgsHead {
                case: case.code(),
                fmt: 1,
                w: 8,
                h: 8,
                ..M25ArgsHead::default()
            }
            .bytes()
            .to_vec();
            raw.extend_from_slice(payload);
            let got = m25_args_case(&raw).unwrap_or_else(|e| {
                panic!("{} 生 JSON インジェクション回帰失敗: {e}", case.name())
            });
            assert_eq!(got, M25Outcome::Refused);
        }
    }

    // 整数相当浮動小数（0.0 / 5.0 / 4.0 / -2.0 等）を含む生 JSON でも canonical_params と整合し
    // 偽陽性 Internal を起こさず Passed かつ後続オラクル検査を通過する（M25 段 7 監査 R1-M1 回帰）
    let float_int_cases: &[(M25Case, &[u8])] = &[
        (
            M25Case::TextRender,
            br#"{"text":"Ab","fontSize":16.0,"faceIndex":0.0,"scaleLevel":0.0,"fill":{"kind":"solid","color":[255.0,200.0,100.0,255.0]}}"#,
        ),
        (
            M25Case::ShapeRender,
            br#"{"shape":{"kind":"polygon","width":24.0,"height":24.0,"sides":5.0},"scaleLevel":0.0,"fill":{"kind":"solid","color":[120.0,180.0,240.0,255.0]}}"#,
        ),
        (
            M25Case::LayerEffects,
            br#"{"stroke":{"enabled":true,"position":"outside","width":2.0,"color":[240.0,240.0,255.0,255.0],"opacity":90.0},"dropShadow":{"enabled":true,"offsetX":-2.0,"offsetY":3.0,"blur":4.0,"spread":1.0,"color":[0.0,0.0,0.0,255.0],"opacity":75.0}}"#,
        ),
        (
            M25Case::TextEffectsChain,
            br#"{"outerGlow":{"enabled":true,"blur":4.0,"spread":1.0,"color":[80.0,200.0,255.0,255.0],"opacity":80.0}}"#,
        ),
    ];
    for &(case, payload) in float_int_cases {
        let mut raw = M25ArgsHead {
            case: case.code(),
            fmt: 1,
            w: 16,
            h: 16,
            ..M25ArgsHead::default()
        }
        .bytes()
        .to_vec();
        raw.extend_from_slice(payload);
        let got = m25_args_case(&raw)
            .unwrap_or_else(|e| panic!("{} 整数相当浮動小数 JSON 回帰失敗: {e}", case.name()));
        assert_eq!(
            got,
            M25Outcome::Passed,
            "{} 整数相当浮動小数 JSON が Passed になりませんでした",
            case.name()
        );
    }
}

/// `font_decode` のシードが `Decoded` と `Refused`（`sbix`・WOFF2・悪意ある TTC・WOFF1 破損）の両方に届く（M25 段 7）。
#[test]
fn font_decode_seeds_reach_decoded_and_refused() {
    use kura_test_support::testing::font_decode_fuzz::{
        FontFuzzOutcome, font_decode_case, font_decode_seeds,
    };
    let mut decoded = 0usize;
    let mut refused = 0usize;
    for (i, s) in font_decode_seeds().iter().enumerate() {
        let got = font_decode_case(s).unwrap_or_else(|e| panic!("font_decode シード {i}：{e}"));
        match got {
            FontFuzzOutcome::Decoded => decoded += 1,
            FontFuzzOutcome::Refused => refused += 1,
        }
    }
    assert!(decoded >= 5, "font_decode Decoded シードが不足: {decoded}");
    assert!(refused >= 8, "font_decode Refused シードが不足: {refused}");
}

/// `document`・`doc_parts`・`recipe` の M25 文字・図形・レイヤー効果種がそれぞれの対象の確認を通る（M25 段 7）。
#[test]
fn m25_seeds_pass_their_targets() {
    let all = targets();
    let get = |name: &str| {
        all.iter()
            .find(|(t, _)| *t == name)
            .map(|(_, s)| s.clone())
            .unwrap()
    };
    let m25_docs: Vec<Vec<u8>> = get("document")
        .into_iter()
        .filter(|s| {
            let txt = String::from_utf8_lossy(s);
            txt.contains("\"text.render\"") || txt.contains("\"shape.render\"")
        })
        .collect();
    assert_eq!(m25_docs.len(), 2);
    for s in &m25_docs {
        fuzz_document(s).unwrap();
    }
    let m25_recipes: Vec<Vec<u8>> = recipe_seeds()
        .into_iter()
        .filter(|s| {
            let txt = String::from_utf8_lossy(s);
            txt.contains("\"shape.render\"") && txt.contains("\"layer.effects\"")
        })
        .collect();
    assert_eq!(m25_recipes.len(), 1);
    for s in &m25_recipes {
        fuzz_recipe(s).unwrap();
    }
    for s in get("doc_parts") {
        fuzz_doc_parts(&s).unwrap();
    }
}

/// M33a の文書・レシピシード（局所トーン＋かすみの除去）。
fn m33a_seed_doc() -> Graph {
    let mut g = Graph::new_single();
    g.push_linear(
        "adjust.local_tone",
        1,
        json!({ "clarity": 40.0, "shadows": 35.0, "highlights": -25.0, "radius": 16.0 }),
        0,
    )
    .unwrap();
    g.push_linear(
        "adjust.dehaze",
        1,
        json!({ "amount": 60.0, "radius": 12.0 }),
        0,
    )
    .unwrap();
    g
}

/// `document`・`doc_parts`・`recipe` の M33a（`adjust.local_tone`・`adjust.dehaze`）シードがそれぞれの対象の確認を通る。
#[test]
fn m33a_seeds_pass_their_targets() {
    let all = targets();
    let get = |name: &str| {
        all.iter()
            .find(|(t, _)| *t == name)
            .map(|(_, s)| s.clone())
            .unwrap()
    };
    let m33a_docs: Vec<Vec<u8>> = get("document")
        .into_iter()
        .filter(|s| {
            let txt = String::from_utf8_lossy(s);
            txt.contains("\"adjust.local_tone\"") && txt.contains("\"adjust.dehaze\"")
        })
        .collect();
    assert_eq!(m33a_docs.len(), 1);
    for s in &m33a_docs {
        fuzz_document(s).unwrap();
    }
    let m33a_recipes: Vec<Vec<u8>> = recipe_seeds()
        .into_iter()
        .filter(|s| {
            let txt = String::from_utf8_lossy(s);
            txt.contains("\"adjust.local_tone\"") && txt.contains("\"adjust.dehaze\"")
        })
        .collect();
    assert_eq!(m33a_recipes.len(), 1);
    for s in &m33a_recipes {
        fuzz_recipe(s).unwrap();
    }
    for s in get("doc_parts") {
        fuzz_doc_parts(&s).unwrap();
    }
}

/// M34a の文書・レシピシード（スペクトログラム帯域編集）。
fn m34a_seed_doc() -> Graph {
    let mut g = Graph::new_single();
    g.push_linear(
        "audio.band_edit",
        1,
        json!({
            "fftSize": 2048,
            "regions": [
                {
                    "startFrame": 500,
                    "endFrame": 6000,
                    "lowHz": 800.0,
                    "highHz": 2400.0,
                    "gainDb": -48.0,
                    "featherMs": 10.0,
                    "featherOct": 0.15,
                    "channel": "all"
                },
                {
                    "startFrame": 2000,
                    "endFrame": 8000,
                    "lowHz": 3000.0,
                    "highHz": 6000.0,
                    "gainDb": -12.0,
                    "featherMs": 5.0,
                    "featherOct": 0.1,
                    "channel": "side"
                }
            ]
        }),
        0,
    )
    .unwrap();
    g
}

/// `document`・`doc_parts`・`recipe` の M34a（`audio.band_edit`）シードがそれぞれの対象の確認を通る。
#[test]
fn m34a_seeds_pass_their_targets() {
    let all = targets();
    let get = |name: &str| {
        all.iter()
            .find(|(t, _)| *t == name)
            .map(|(_, s)| s.clone())
            .unwrap()
    };
    let m34a_docs: Vec<Vec<u8>> = get("document")
        .into_iter()
        .filter(|s| String::from_utf8_lossy(s).contains("\"audio.band_edit\""))
        .collect();
    assert_eq!(m34a_docs.len(), 1);
    for s in &m34a_docs {
        fuzz_document(s).unwrap();
    }
    let m34a_recipes: Vec<Vec<u8>> = recipe_seeds()
        .into_iter()
        .filter(|s| String::from_utf8_lossy(s).contains("\"audio.band_edit\""))
        .collect();
    assert_eq!(m34a_recipes.len(), 1);
    for s in &m34a_recipes {
        fuzz_recipe(s).unwrap();
    }
}

/// M34b の文書種（シームレスループクロスフェード）。
fn m34b_seed_doc() -> Graph {
    let mut g = Graph::new_single();
    g.push_linear(
        "audio.loop_crossfade",
        1,
        json!({
            "loop": { "start": 2000, "end": 8000 },
            "fadeMs": 50.0,
            "curve": "equalPower"
        }),
        0,
    )
    .unwrap();
    g
}

/// `document`・`doc_parts` の M34b（`audio.loop_crossfade`）シードがそれぞれの対象の確認を通る。
#[test]
fn m34b_seeds_pass_their_targets() {
    let all = targets();
    let get = |name: &str| {
        all.iter()
            .find(|(t, _)| *t == name)
            .map(|(_, s)| s.clone())
            .unwrap()
    };
    let m34b_docs: Vec<Vec<u8>> = get("document")
        .into_iter()
        .filter(|s| String::from_utf8_lossy(s).contains("\"audio.loop_crossfade\""))
        .collect();
    assert_eq!(m34b_docs.len(), 1);
    for s in &m34b_docs {
        fuzz_document(s).unwrap();
    }
}
