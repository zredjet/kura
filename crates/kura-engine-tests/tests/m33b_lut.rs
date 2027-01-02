//! M33b：3D LUT（`.cube`）値型・`CubeCodec`・`adjust.lut_3d`・明示的ホワイトリスト書き出しの統合テスト。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::io::Cursor;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use kura_engine::codec::cube::{CubeCodec, DEC_ID, FORMAT, format_cube};
use kura_engine::codec::{CodecSet, Decoder, format_by_ext, format_by_id};
use kura_engine::digest::Hasher;
use kura_engine::doc::{
    DecodeOptions, Graph, InputId, InputRole, InputSlot, NodeId, OutputId, PortRef,
    WorkingColorSpace,
};
use kura_engine::imaging::color::{self, ColorSpace};
use kura_engine::limits::Limits;
use kura_engine::lut_export::{LUT_EXPORT_ALLOWLIST, check_lut_exportable, export_graph_to_cube};
use kura_engine::monitor::{Monitor, NoMonitor};
use kura_engine::ops::adjust::lut_3d::eval_tetrahedral;
use kura_engine::render::cache::{FingerprintedInput, NodeCache, RenderOptions};
use kura_engine::render::preview::MAX_LEVEL;
use kura_engine::render::region::Area;
use kura_engine::render::{Engine, InputValue};
use kura_engine::shape::ValueKind;
use kura_engine::testgen::{InputGen, LutPreset};
use kura_engine::value::{Image, ImageMeta, Lut3d, PixelFormat, Raster, Value};
use kura_engine::{Digest, EngineError, IssueCode};
use kura_test_support::testing::region::{corrupt_outside, only_tiles};
use serde_json::json;

struct CancelAfter(AtomicUsize);

impl Monitor for CancelAfter {
    fn canceled(&self) -> bool {
        let cur = self.0.load(Ordering::Relaxed);
        if cur == 0 {
            true
        } else {
            self.0.fetch_sub(1, Ordering::Relaxed);
            false
        }
    }
    fn progress(&self, _done: u64, _total: u64) {}
}

fn identity_cube(size: u32, title: Option<&str>) -> String {
    let mut s = String::new();
    if let Some(t) = title {
        s.push_str(&format!("TITLE \"{t}\"\n"));
    }
    s.push_str("# comment line\n\n");
    s.push_str(&format!("LUT_3D_SIZE {size}\n"));
    let max = (size - 1) as f32;
    for b in 0..size {
        for g in 0..size {
            for r in 0..size {
                s.push_str(&format!(
                    "{:.6} {:.6} {:.6}\n",
                    r as f32 / max,
                    g as f32 / max,
                    b as f32 / max
                ));
            }
        }
    }
    s
}

#[test]
fn cube_is_never_in_library_formats_but_codecset_resolves_it() {
    assert!(format_by_id("cube").is_none());
    assert!(format_by_ext("cube").is_none());
    let codecs = CodecSet::pinned();
    let decs = codecs.decoders_for("cube");
    assert_eq!(decs.len(), 1);
    assert_eq!(decs[0].id(), DEC_ID);
    assert!(decs[0].reproducible());
}

#[test]
fn cube_parser_accepts_valid_crlf_comments_domain_and_roundtrips() {
    let mut text = String::new();
    text.push_str("# Adobe Cube 1.0\r\n");
    text.push_str("TITLE \"Film Test\"\r\n");
    text.push_str("DOMAIN_MIN -0.0 0.0 0.0\r\n");
    text.push_str("DOMAIN_MAX 2.0 2.0 2.0\r\n");
    text.push_str("LUT_3D_SIZE 2\r\n");
    text.push_str("0 0 0\r\n1e0 0 0\r\n0 1 0\r\n1 1 0\r\n0 0 1\r\n1 0 1\r\n0 1 1\r\n1 1 1\r\n");

    let codec = CubeCodec;
    let limits = Limits::default();
    let shape = codec
        .shape(
            &mut Cursor::new(text.as_bytes()),
            FORMAT,
            &DecodeOptions::default(),
            &limits,
        )
        .unwrap();
    let val = codec
        .decode(
            &mut Cursor::new(text.as_bytes()),
            FORMAT,
            &DecodeOptions::default(),
            &limits,
            &NoMonitor,
        )
        .unwrap();
    assert!(shape.admits(&val.shape()));
    assert_eq!(val.kind(), ValueKind::Lut);
    assert!(val.is_complete());
    assert!(!val.holes_read());

    let Value::Lut(lut) = &val else { panic!() };
    assert_eq!(lut.size(), 2);
    assert_eq!(lut.title(), Some("Film Test"));
    assert_eq!(lut.raw_bytes(), text.as_bytes());

    let formatted = format_cube(lut);
    assert!(!formatted.contains('\r'));
    assert!(!formatted.contains("-0.000000"));
    assert!(formatted.starts_with("TITLE \"Film Test\"\nLUT_3D_SIZE 2\n"));
    let reparsed = codec
        .decode(
            &mut Cursor::new(formatted.as_bytes()),
            FORMAT,
            &DecodeOptions::default(),
            &limits,
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(val.digest().unwrap(), reparsed.digest().unwrap());

    // -0.0 と +0.0 は同じダイジェスト（kura-lut-v1 ドメインタグ）
    let mut manual_h = Hasher::new("kura-lut-v1");
    manual_h.u32(2);
    for _ in 0..3 {
        manual_h.u32(0.0f32.to_bits());
    }
    for _ in 0..3 {
        manual_h.u32(2.0f32.to_bits());
    }
    for e in lut.entries() {
        for &c in e {
            manual_h.u32(if c == 0.0 {
                0.0f32.to_bits()
            } else {
                c.to_bits()
            });
        }
    }
    assert_eq!(val.digest().unwrap(), manual_h.finish());
}

#[test]
fn cube_parser_rejects_invalid_inputs_and_respects_cancel() {
    let codec = CubeCodec;
    let limits = Limits::default();
    let bad_cases = [
        ("", "empty"),
        ("LUT_1D_SIZE 2\n0 0 0\n1 1 1\n", "1d"),
        ("LUT_3D_SIZE 1\n0 0 0\n", "size-too-small"),
        ("LUT_3D_SIZE 66\n", "size-too-large"),
        (
            "TITLE \"unclosed\nLUT_3D_SIZE 2\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n",
            "title-unclosed",
        ),
        (
            "TITLE \"a\"\nTITLE \"b\"\nLUT_3D_SIZE 2\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n",
            "dup-title",
        ),
        (
            "UNKNOWN 1\nLUT_3D_SIZE 2\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n",
            "unknown-keyword",
        ),
        ("LUT_3D_SIZE 2\n0 0 0\n0 0 0\n", "wrong-count-short"),
        (
            "LUT_3D_SIZE 2\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n",
            "wrong-count-long",
        ),
        (
            "LUT_3D_SIZE 2\nDOMAIN_MIN 1 0 0\nDOMAIN_MAX 1 1 1\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n",
            "domain-inverted",
        ),
        (
            "LUT_3D_SIZE 2\nNaN 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n",
            "nan",
        ),
        (
            "LUT_3D_SIZE 2\n-inf 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n",
            "neginf",
        ),
        (
            "LUT_3D_SIZE 2\n1e40 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n",
            "overflow-inf",
        ),
        (
            "LUT_3D_SIZE 2\nLUT_3D_SIZE 2\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n",
            "dup-size",
        ),
    ];
    for (src, label) in bad_cases {
        let res = codec.decode(
            &mut Cursor::new(src.as_bytes()),
            FORMAT,
            &DecodeOptions::default(),
            &limits,
            &NoMonitor,
        );
        assert!(res.is_err(), "{label} should be rejected");
    }

    let tight = Limits {
        max_lut_bytes: 32,
        ..Limits::default()
    };
    let big = identity_cube(2, Some("Too Big For 32 Bytes"));
    let err = codec
        .decode(
            &mut Cursor::new(big.as_bytes()),
            FORMAT,
            &DecodeOptions::default(),
            &tight,
            &NoMonitor,
        )
        .unwrap_err();
    assert!(matches!(err, EngineError::Limit(_)), "{err:?}");

    let cancel_mon = CancelAfter(AtomicUsize::new(0));
    let err = codec
        .decode(
            &mut Cursor::new(big.as_bytes()),
            FORMAT,
            &DecodeOptions::default(),
            &limits,
            &cancel_mon,
        )
        .unwrap_err();
    assert!(matches!(err, EngineError::Canceled), "{err:?}");
}

#[test]
fn tetrahedral_interpolation_exact_on_all_six_simplices() {
    let entries: Vec<[f32; 3]> = (0..8)
        .map(|i| {
            let r = (i & 1) as f32;
            let g = ((i >> 1) & 1) as f32;
            let b = ((i >> 2) & 1) as f32;
            [
                0.2 * r + 0.3 * g + 0.4 * b + 0.05,
                0.7 * g + 0.1 * r,
                0.5 * b + 0.25 * r,
            ]
        })
        .collect();
    let lut = Lut3d::new(
        2,
        [0.0; 3],
        [1.0; 3],
        None,
        Arc::from(entries),
        Arc::from([]),
    )
    .unwrap();
    // 線形写像なので 6 四面体すべてで厳密一致
    let samples = [
        [0.8, 0.4, 0.1], // r >= g >= b
        [0.8, 0.2, 0.5], // r >= b > g
        [0.4, 0.2, 0.8], // b > r >= g
        [0.4, 0.8, 0.1], // g > r >= b
        [0.2, 0.8, 0.5], // g >= b > r
        [0.1, 0.4, 0.8], // b > g > r
        [0.0, 0.0, 0.0],
        [1.0, 1.0, 1.0],
        [0.5, 0.5, 0.5],
    ];
    for [r, g, b] in samples {
        let got = eval_tetrahedral(&lut, [r, g, b]);
        let want = [
            0.2 * r + 0.3 * g + 0.4 * b + 0.05,
            0.7 * g + 0.1 * r,
            0.5 * b + 0.25 * r,
        ];
        for c in 0..3 {
            assert!(
                (got[c] - want[c]).abs() < 1e-6,
                "{:?} c={c}: {got:?} vs {want:?}",
                [r, g, b]
            );
        }
    }
}

fn lut_graph(params: serde_json::Value, wcs: Option<WorkingColorSpace>) -> Graph {
    let mut g = Graph::new_single();
    g.working_color_space = wcs;
    g.inputs.push(InputSlot {
        id: InputId(1),
        role: InputRole::Fixed {
            hash: Digest([7; 32]),
        },
        decode: DecodeOptions::default(),
    });
    let id = kura_engine::NodeId(g.next_id);
    g.next_id += 1;
    g.nodes.push(kura_engine::Node {
        id,
        op: "adjust.lut_3d".into(),
        v: 1,
        params,
        inputs: vec![
            PortRef::Input { id: InputId(0) },
            PortRef::Input { id: InputId(1) },
        ],
        seed: 42,
        enabled: true,
        meta: None,
    });
    g.outputs[0].from = PortRef::Node { id };
    g
}

#[test]
fn lut_3d_preserves_indexed_and_identity_shares_tiles_and_warns_non_srgb_icc() {
    let engine = Engine::new().unwrap();
    let lut = InputGen::Lut {
        preset: LutPreset::WarmFilm4,
    }
    .generate()
    .unwrap();
    let lut_src = lut.digest().unwrap();

    // intensity == 0.0 はビット完全素通し（Gray8 維持・タイル共有）
    let g_zero = lut_graph(json!({ "intensity": 0.0, "colorSpace": "working" }), None);
    let gray = InputGen::Noise {
        w: 300,
        h: 40,
        fmt: PixelFormat::Gray8,
        seed: 1,
    }
    .generate()
    .unwrap();
    let gray_src = gray.digest().unwrap();
    let plan0 = engine
        .compile(
            &g_zero,
            &BTreeMap::from([(InputId(0), gray.shape()), (InputId(1), lut.shape())]),
        )
        .unwrap();
    let r0 = engine
        .render(
            &plan0,
            &BTreeMap::from([
                (
                    InputId(0),
                    InputValue {
                        value: gray.clone(),
                        source: gray_src,
                    },
                ),
                (
                    InputId(1),
                    InputValue {
                        value: lut.clone(),
                        source: lut_src,
                    },
                ),
            ]),
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(r0.outputs[0].value.shape(), gray.shape());
    assert_eq!(r0.outputs[0].digest, gray_src);
    if let (Value::Image(a), Value::Image(b)) = (&gray, &r0.outputs[0].value) {
        assert!(a.px.shares_tile(&b.px, 0, 0));
    }

    // Indexed8 はパレットのみ書き換え、タイル共有・パレットアルファ保持
    let g_full = lut_graph(json!({ "intensity": 100.0, "colorSpace": "working" }), None);
    let idx = InputGen::Noise {
        w: 32,
        h: 24,
        fmt: PixelFormat::Indexed8,
        seed: 2,
    }
    .generate()
    .unwrap();
    let idx_src = idx.digest().unwrap();
    let plan_i = engine
        .compile(
            &g_full,
            &BTreeMap::from([(InputId(0), idx.shape()), (InputId(1), lut.shape())]),
        )
        .unwrap();
    let ri = engine
        .render(
            &plan_i,
            &BTreeMap::from([
                (
                    InputId(0),
                    InputValue {
                        value: idx.clone(),
                        source: idx_src,
                    },
                ),
                (
                    InputId(1),
                    InputValue {
                        value: lut.clone(),
                        source: lut_src,
                    },
                ),
            ]),
            &NoMonitor,
        )
        .unwrap();
    if let (Value::Image(a), Value::Image(b)) = (&idx, &ri.outputs[0].value) {
        assert_eq!(b.px.format(), PixelFormat::Indexed8);
        assert!(a.px.shares_tile(&b.px, 0, 0));
        let pa = a.px.palette().unwrap();
        let pb = b.px.palette().unwrap();
        assert_eq!(pa.colors.len(), pb.colors.len());
        for (ca, cb) in pa.colors.iter().zip(&pb.colors) {
            assert_eq!(ca[3], cb[3]);
        }
        assert_ne!(pa.colors, pb.colors);
    } else {
        panic!();
    }

    // 非 sRGB ICC（Adobe RGB）で colorSpace == working なら ColorSpaceAssumed を 1 回警告
    let mut adobe_img = match (InputGen::Noise {
        w: 8,
        h: 8,
        fmt: PixelFormat::Rgb8,
        seed: 3,
    })
    .generate()
    .unwrap()
    {
        Value::Image(i) => (*i).clone(),
        _ => panic!(),
    };
    adobe_img.meta.icc = Some(color::standard_icc(ColorSpace::AdobeRgb));
    let adobe_val = Value::Image(Arc::new(adobe_img));
    let adobe_src = adobe_val.digest().unwrap();
    let plan_w = engine
        .compile(
            &g_full,
            &BTreeMap::from([(InputId(0), adobe_val.shape()), (InputId(1), lut.shape())]),
        )
        .unwrap();
    let rw = engine
        .render(
            &plan_w,
            &BTreeMap::from([
                (
                    InputId(0),
                    InputValue {
                        value: adobe_val,
                        source: adobe_src,
                    },
                ),
                (
                    InputId(1),
                    InputValue {
                        value: lut.clone(),
                        source: lut_src,
                    },
                ),
            ]),
            &NoMonitor,
        )
        .unwrap();
    let warns = rw
        .warnings
        .iter()
        .filter(|w| w.code == IssueCode::ColorSpaceAssumed)
        .count();
    assert_eq!(
        warns, 1,
        "expected 1 ColorSpaceAssumed warning: {:?}",
        rw.warnings
    );

    // Preview::Scaled は Shape::Lut を無縮小素通し
    let photo = InputGen::Photo {
        w: 300,
        h: 200,
        seed: 9,
    }
    .generate()
    .unwrap();
    let photo_src = photo.digest().unwrap();
    let plan_p = engine
        .compile(
            &g_full,
            &BTreeMap::from([(InputId(0), photo.shape()), (InputId(1), lut.shape())]),
        )
        .unwrap();
    let fin = BTreeMap::from([
        (
            InputId(0),
            FingerprintedInput::new(photo.clone(), photo_src).unwrap(),
        ),
        (
            InputId(1),
            FingerprintedInput::new(lut.clone(), lut_src).unwrap(),
        ),
    ]);
    for level in 1..=MAX_LEVEL {
        let lp = engine.plan_level(&plan_p, level).unwrap();
        assert_eq!(lp.fallback, None, "level {level} should stay scaled");
        let mut cache = NodeCache::new(1 << 28);
        let out = engine
            .render_cached(
                &lp.plan,
                &fin,
                &mut cache,
                &RenderOptions::default(),
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(out.outputs.len(), 1);
    }

    // corrupt_outside / only_tiles は Value::Lut をそのまま通す
    let keep = Area::rect(0, kura_engine::geom::IRect::new(0, 0, 10, 10));
    assert_eq!(
        corrupt_outside(&lut, &keep, 1).unwrap().digest().unwrap(),
        lut_src
    );
    assert_eq!(only_tiles(&lut, &keep).unwrap().digest().unwrap(), lut_src);
}

#[test]
fn lut_export_allowlist_checks_and_roundtrip_parity() {
    assert_eq!(LUT_EXPORT_ALLOWLIST.len(), 13);
    assert!(LUT_EXPORT_ALLOWLIST.contains(&"adjust.lut_3d"));
    assert!(!LUT_EXPORT_ALLOWLIST.contains(&"adjust.dehaze"));
    assert!(!LUT_EXPORT_ALLOWLIST.contains(&"adjust.local_tone"));
    assert!(!LUT_EXPORT_ALLOWLIST.contains(&"adjust.auto_levels"));
    assert!(!LUT_EXPORT_ALLOWLIST.contains(&"adjust.auto_white_balance"));

    let engine = Engine::new().unwrap();

    // 無効化された非許可ノードは無視し、有効な非許可ノードはブロックとして報告
    let mut g = Graph::new_single();
    g.push_linear("adjust.exposure", 1, json!({ "ev": 0.5 }), 1)
        .unwrap();
    g.push_linear("filter.gaussian_blur", 1, json!({ "radius": 2.0 }), 2)
        .unwrap();
    assert_eq!(
        check_lut_exportable(&g),
        Err(vec!["filter.gaussian_blur".to_string()])
    );
    g.nodes[1].enabled = false;
    assert_eq!(check_lut_exportable(&g), Ok(()));

    // 無効サイズ拒否
    let err = export_graph_to_cube(
        &engine,
        &g,
        &BTreeMap::new(),
        None,
        None,
        32,
        Some("bad"),
        &NoMonitor,
    )
    .unwrap_err();
    assert!(matches!(err, EngineError::Invalid(_)), "{err:?}");

    // 17 / 33 書き出し + DisplayP3 連鎖（adjust.exposure + adjust.lut_3d）のパリティ検証
    let mut chain = lut_graph(
        json!({ "intensity": 80.0, "colorSpace": "srgb" }),
        Some(WorkingColorSpace::DisplayP3),
    );
    chain
        .push_linear("adjust.exposure", 1, json!({ "ev": 0.25 }), 99)
        .unwrap();
    let warm = InputGen::Lut {
        preset: LutPreset::WarmFilm4,
    }
    .generate()
    .unwrap();
    let warm_src = warm.digest().unwrap();
    let fixed = BTreeMap::from([(
        InputId(1),
        FingerprintedInput::new(warm.clone(), warm_src).unwrap(),
    )]);
    let cube_text = export_graph_to_cube(
        &engine,
        &chain,
        &fixed,
        Some(WorkingColorSpace::DisplayP3),
        None,
        17,
        Some("P3 Chain"),
        &NoMonitor,
    )
    .unwrap();
    let exported_val = CubeCodec
        .decode(
            &mut Cursor::new(cube_text.as_bytes()),
            FORMAT,
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap();

    // 実グラフ描画と書き出した 3D LUT 適用結果が極めて近い（RGB8 で最大差 <= 2）
    let sample = Value::Image(Arc::new(Image {
        px: Raster::filled(8, 8, PixelFormat::Rgb8, None, &[110, 140, 90]).unwrap(),
        meta: ImageMeta {
            icc: Some(color::standard_icc(ColorSpace::DisplayP3)),
            ..ImageMeta::default()
        },
    }));
    let sample_src = sample.digest().unwrap();
    let direct_plan = engine
        .compile(
            &chain,
            &BTreeMap::from([(InputId(0), sample.shape()), (InputId(1), warm.shape())]),
        )
        .unwrap();
    let direct_out = engine
        .render(
            &direct_plan,
            &BTreeMap::from([
                (
                    InputId(0),
                    InputValue {
                        value: sample.clone(),
                        source: sample_src,
                    },
                ),
                (
                    InputId(1),
                    InputValue {
                        value: warm,
                        source: warm_src,
                    },
                ),
            ]),
            &NoMonitor,
        )
        .unwrap();
    let baked_graph = lut_graph(
        json!({ "intensity": 100.0, "colorSpace": "working" }),
        Some(WorkingColorSpace::DisplayP3),
    );
    let baked_plan = engine
        .compile(
            &baked_graph,
            &BTreeMap::from([
                (InputId(0), sample.shape()),
                (InputId(1), exported_val.shape()),
            ]),
        )
        .unwrap();
    let baked_out = engine
        .render(
            &baked_plan,
            &BTreeMap::from([
                (
                    InputId(0),
                    InputValue {
                        value: sample,
                        source: sample_src,
                    },
                ),
                (
                    InputId(1),
                    InputValue {
                        value: exported_val.clone(),
                        source: exported_val.digest().unwrap(),
                    },
                ),
            ]),
            &NoMonitor,
        )
        .unwrap();
    if let (Value::Image(d), Value::Image(b)) =
        (&direct_out.outputs[0].value, &baked_out.outputs[0].value)
    {
        let pd = d.px.pixel(0, 0).unwrap();
        let pb = b.px.pixel(0, 0).unwrap();
        for c in 0..3 {
            assert!(
                pd[c].abs_diff(pb[c]) <= 2,
                "channel {c}: direct={pd:?} baked={pb:?}"
            );
        }
    } else {
        panic!();
    }
}

#[test]
fn h3_source_icc_precedence_all_cs_warnings_extended_domain_and_gray_icc_replacement() {
    let engine = Engine::new().unwrap();

    // H3a: DisplayP3 文書上で color.convert(sRGB) した下流の adjust.lut_3d(srgb) は sRGB として評価される
    let warm = InputGen::Lut {
        preset: LutPreset::WarmFilm4,
    }
    .generate()
    .unwrap();
    let warm_src = warm.digest().unwrap();
    let px_p3 = [52_000u16, 12_000, 8_000]
        .into_iter()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    let p3_img = Value::Image(Arc::new(Image {
        px: Raster::filled(8, 8, PixelFormat::Rgb16, None, &px_p3).unwrap(),
        meta: ImageMeta {
            icc: Some(color::standard_icc(ColorSpace::DisplayP3)),
            ..ImageMeta::default()
        },
    }));
    let p3_src = p3_img.digest().unwrap();

    let mut conv_then_lut = Graph::new_single();
    conv_then_lut.working_color_space = Some(WorkingColorSpace::DisplayP3);
    conv_then_lut.inputs.push(kura_engine::doc::InputSlot {
        id: InputId(1),
        role: InputRole::Fixed {
            hash: Digest([0x33; 32]),
        },
        decode: DecodeOptions::default(),
    });
    conv_then_lut.nodes.push(kura_engine::doc::Node {
        id: NodeId(0),
        op: "color.convert".into(),
        v: 1,
        params: json!({ "target": "srgb" }),
        inputs: vec![PortRef::Input { id: InputId(0) }],
        seed: 0,
        enabled: true,
        meta: None,
    });
    conv_then_lut.nodes.push(kura_engine::doc::Node {
        id: NodeId(1),
        op: "adjust.lut_3d".into(),
        v: 1,
        params: json!({ "intensity": 100.0, "colorSpace": "srgb" }),
        inputs: vec![
            PortRef::Node { id: NodeId(0) },
            PortRef::Input { id: InputId(1) },
        ],
        seed: 0,
        enabled: true,
        meta: None,
    });
    conv_then_lut.next_id = 2;
    conv_then_lut.outputs[0].from = PortRef::Node { id: NodeId(1) };

    let plan_conv = engine
        .compile(
            &conv_then_lut,
            &BTreeMap::from([(InputId(0), p3_img.shape()), (InputId(1), warm.shape())]),
        )
        .unwrap();
    let out_conv = engine
        .render(
            &plan_conv,
            &BTreeMap::from([
                (
                    InputId(0),
                    InputValue {
                        value: p3_img.clone(),
                        source: p3_src,
                    },
                ),
                (
                    InputId(1),
                    InputValue {
                        value: warm.clone(),
                        source: warm_src,
                    },
                ),
            ]),
            &NoMonitor,
        )
        .unwrap();

    // 同じ変換済み sRGB 画像へ working LUT を適用した結果と 1 ビット完全一致すること
    let mut only_conv = Graph::new_single();
    only_conv.working_color_space = Some(WorkingColorSpace::DisplayP3);
    only_conv
        .push_linear("color.convert", 1, json!({ "target": "srgb" }), 0)
        .unwrap();
    let srgb_val = engine
        .render(
            &engine
                .compile(&only_conv, &BTreeMap::from([(InputId(0), p3_img.shape())]))
                .unwrap(),
            &BTreeMap::from([(
                InputId(0),
                InputValue {
                    value: p3_img.clone(),
                    source: p3_src,
                },
            )]),
            &NoMonitor,
        )
        .unwrap()
        .outputs[0]
        .value
        .clone();
    let direct_srgb_g = lut_graph(
        json!({ "intensity": 100.0, "colorSpace": "working" }),
        Some(WorkingColorSpace::Srgb),
    );
    let out_direct = engine
        .render(
            &engine
                .compile(
                    &direct_srgb_g,
                    &BTreeMap::from([(InputId(0), srgb_val.shape()), (InputId(1), warm.shape())]),
                )
                .unwrap(),
            &BTreeMap::from([
                (
                    InputId(0),
                    InputValue {
                        value: srgb_val.clone(),
                        source: srgb_val.digest().unwrap(),
                    },
                ),
                (
                    InputId(1),
                    InputValue {
                        value: warm.clone(),
                        source: warm_src,
                    },
                ),
            ]),
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(
        out_conv.outputs[0].value.digest().unwrap(),
        out_direct.outputs[0].value.digest().unwrap()
    );

    // H3b: 未管理 ICC（Adobe RGB）で srgb / displayP3 の両方でも ColorSpaceAssumed 警告が出る
    let adobe_img = Value::Image(Arc::new(Image {
        px: Raster::filled(4, 4, PixelFormat::Rgb8, None, &[120, 140, 160]).unwrap(),
        meta: ImageMeta {
            icc: Some(color::standard_icc(ColorSpace::AdobeRgb)),
            ..ImageMeta::default()
        },
    }));
    let adobe_src = adobe_img.digest().unwrap();
    for cs in ["working", "srgb", "displayP3"] {
        let g = lut_graph(json!({ "intensity": 100.0, "colorSpace": cs }), None);
        let plan = engine
            .compile(
                &g,
                &BTreeMap::from([(InputId(0), adobe_img.shape()), (InputId(1), warm.shape())]),
            )
            .unwrap();
        let out = engine
            .render(
                &plan,
                &BTreeMap::from([
                    (
                        InputId(0),
                        InputValue {
                            value: adobe_img.clone(),
                            source: adobe_src,
                        },
                    ),
                    (
                        InputId(1),
                        InputValue {
                            value: warm.clone(),
                            source: warm_src,
                        },
                    ),
                ]),
                &NoMonitor,
            )
            .unwrap();
        assert!(
            out.warnings
                .iter()
                .any(|w| w.code == IssueCode::ColorSpaceAssumed),
            "expected ColorSpaceAssumed for colorSpace={cs}, got {:?}",
            out.warnings
        );
    }

    // H3c: 拡張ドメイン [-0.5, 1.5] の恒等 LUT なら飽和 DisplayP3 赤が sRGB 往復でクリップされない
    let mut ext_cube =
        String::from("LUT_3D_SIZE 2\nDOMAIN_MIN -0.5 -0.5 -0.5\nDOMAIN_MAX 1.5 1.5 1.5\n");
    for b in [-0.5_f32, 1.5] {
        for g in [-0.5_f32, 1.5] {
            for r in [-0.5_f32, 1.5] {
                ext_cube.push_str(&format!("{r} {g} {b}\n"));
            }
        }
    }
    let ext_lut = CubeCodec
        .decode(
            &mut Cursor::new(ext_cube.as_bytes()),
            FORMAT,
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    let px_red = [65_535u16, 0, 0]
        .into_iter()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    let sat_p3_red = Value::Image(Arc::new(Image {
        px: Raster::filled(4, 4, PixelFormat::Rgb16, None, &px_red).unwrap(),
        meta: ImageMeta {
            icc: Some(color::standard_icc(ColorSpace::DisplayP3)),
            ..ImageMeta::default()
        },
    }));
    let ext_g = lut_graph(
        json!({ "intensity": 100.0, "colorSpace": "srgb" }),
        Some(WorkingColorSpace::DisplayP3),
    );
    let ext_out = engine
        .render(
            &engine
                .compile(
                    &ext_g,
                    &BTreeMap::from([
                        (InputId(0), sat_p3_red.shape()),
                        (InputId(1), ext_lut.shape()),
                    ]),
                )
                .unwrap(),
            &BTreeMap::from([
                (
                    InputId(0),
                    InputValue {
                        value: sat_p3_red.clone(),
                        source: sat_p3_red.digest().unwrap(),
                    },
                ),
                (
                    InputId(1),
                    InputValue {
                        value: ext_lut,
                        source: Digest([0x44; 32]),
                    },
                ),
            ]),
            &NoMonitor,
        )
        .unwrap();
    if let Value::Image(img) = &ext_out.outputs[0].value {
        let px = img.px.pixel(0, 0).unwrap();
        let r = u16::from_le_bytes([px[0], px[1]]);
        let g = u16::from_le_bytes([px[2], px[3]]);
        let b = u16::from_le_bytes([px[4], px[5]]);
        assert!(r >= 65_500 && g <= 40 && b <= 40, "got ({r}, {g}, {b})");
    } else {
        panic!();
    }

    // H3d: GRAY ICC タグ付き Gray16 を RGB16 へ拡張したとき、GRAY ICC が残らない
    let gray_img = Value::Image(Arc::new(Image {
        px: Raster::filled(4, 4, PixelFormat::Gray16, None, &30_000u16.to_le_bytes()).unwrap(),
        meta: ImageMeta {
            icc: Some(color::standard_gray_icc(ColorSpace::Srgb)),
            ..ImageMeta::default()
        },
    }));
    let gray_g = lut_graph(json!({ "intensity": 100.0, "colorSpace": "working" }), None);
    let gray_out = engine
        .render(
            &engine
                .compile(
                    &gray_g,
                    &BTreeMap::from([(InputId(0), gray_img.shape()), (InputId(1), warm.shape())]),
                )
                .unwrap(),
            &BTreeMap::from([
                (
                    InputId(0),
                    InputValue {
                        value: gray_img.clone(),
                        source: gray_img.digest().unwrap(),
                    },
                ),
                (
                    InputId(1),
                    InputValue {
                        value: warm,
                        source: warm_src,
                    },
                ),
            ]),
            &NoMonitor,
        )
        .unwrap();
    if let Value::Image(img) = &gray_out.outputs[0].value {
        assert_eq!(img.px.format(), PixelFormat::Rgb16);
        let icc_bytes = img.meta.icc.as_deref().expect("rgb icc assigned");
        assert_ne!(icc_bytes.get(16..20), Some(b"GRAY".as_slice()));
        assert_eq!(icc_bytes.get(16..20), Some(b"RGB ".as_slice()));
    } else {
        panic!();
    }
}

#[test]
fn h4_region_rendering_and_full_invalidation_on_lut_swap() {
    let engine = Engine::new().unwrap();
    let img = Value::Image(Arc::new(Image {
        px: Raster::filled(1024, 1024, PixelFormat::Rgba8, None, &[120, 140, 160, 255]).unwrap(),
        meta: ImageMeta::default(),
    }));
    let img_src = img.digest().unwrap();
    let warm = InputGen::Lut {
        preset: LutPreset::WarmFilm4,
    }
    .generate()
    .unwrap();
    // 同じ Shape（size=4・bytes 一致）の別内容 LUT を作って `pixels_only(Shape::Lut) == false` を検証
    let Value::Lut(warm_lut) = &warm else {
        panic!();
    };
    let mut inv4_entries = warm_lut.entries().to_vec();
    for e in &mut inv4_entries {
        *e = [1.0 - e[0], 1.0 - e[1], 1.0 - e[2]];
    }
    let inv4_tmp = Lut3d::new(
        warm_lut.size(),
        warm_lut.domain_min(),
        warm_lut.domain_max(),
        warm_lut.title().map(str::to_string),
        Arc::from(inv4_entries),
        Arc::from(warm_lut.raw_bytes()),
    )
    .unwrap();
    let inv_text = format_cube(&inv4_tmp);
    let inv_bytes = inv_text.as_bytes();
    let inv = if inv_bytes.len() == warm_lut.raw_bytes().len() {
        CubeCodec
            .decode(
                &mut Cursor::new(inv_bytes),
                FORMAT,
                &DecodeOptions::default(),
                &Limits::default(),
                &NoMonitor,
            )
            .unwrap()
    } else {
        Value::Lut(Arc::new(inv4_tmp))
    };
    assert_eq!(warm.shape(), inv.shape());
    let g = lut_graph(json!({ "intensity": 100.0, "colorSpace": "working" }), None);
    let plan = engine
        .compile(
            &g,
            &BTreeMap::from([(InputId(0), img.shape()), (InputId(1), warm.shape())]),
        )
        .unwrap();
    let mut cache = NodeCache::new(1 << 28);
    let req = kura_engine::render::area::AreaRequest {
        output: OutputId(0),
        area: Area::rect(0, kura_engine::geom::IRect::new(0, 0, 64, 64)),
    };
    let out1 = engine
        .render_area(
            &plan,
            &BTreeMap::from([
                (
                    InputId(0),
                    FingerprintedInput::new(img.clone(), img_src).unwrap(),
                ),
                (
                    InputId(1),
                    FingerprintedInput::new(warm.clone(), warm.digest().unwrap()).unwrap(),
                ),
            ]),
            &mut cache,
            &req,
            None,
            &NoMonitor,
        )
        .unwrap();
    // 1024x1024 のうち 64x64 だけ描くので全タイル有効ではない（真の領域描画）
    assert!(!out1.value.is_complete(), "expected partial region render");
    assert_eq!(out1.stats.region_nodes, 1);

    // LUT 差し替え時は Area::All 無効化され、新しい LUT の画素が返る
    let out2 = engine
        .render_area(
            &plan,
            &BTreeMap::from([
                (InputId(0), FingerprintedInput::new(img, img_src).unwrap()),
                (
                    InputId(1),
                    FingerprintedInput::new(inv.clone(), inv.digest().unwrap()).unwrap(),
                ),
            ]),
            &mut cache,
            &req,
            None,
            &NoMonitor,
        )
        .unwrap();
    assert!(!out2.value.is_complete());
    assert_ne!(
        out1.value.sample(0, 10, 10).unwrap(),
        out2.value.sample(0, 10, 10).unwrap()
    );
}

#[test]
fn h5_bom_inline_comments_at_clamp_shape_monitored_and_title_bytes() {
    // BOM + CRLF + インライン # コメント + TITLE 内の # を受理し、raw_bytes は原本保持
    let mut raw = b"\xef\xbb\xbf".to_vec();
    raw.extend_from_slice(
        b"TITLE \"A # B\" # trailing note\r\nLUT_3D_SIZE 2 # size comment\r\n\
0 0 0 # black\r\n1 0 0\r\n0 1 0\r\n1 1 0\r\n0 0 1\r\n1 0 1\r\n0 1 1\r\n1 1 1\r\n",
    );
    let val = CubeCodec
        .decode(
            &mut Cursor::new(&raw),
            FORMAT,
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    let Value::Lut(lut) = val else { panic!() };
    assert_eq!(lut.title(), Some("A # B"));
    assert_eq!(lut.raw_bytes(), raw.as_slice());
    // at(size, size, size) は (size - 1, size - 1, size - 1) へクランプ
    assert_eq!(lut.at(2, 2, 2), [1.0, 1.0, 1.0]);
    assert_eq!(lut.at(99, 0, 0), [1.0, 0.0, 0.0]);
    // byte_len() に title 長が含まれる
    assert_eq!(
        lut.byte_len(),
        lut.entries_byte_len() + raw.len() as u64 + "A # B".len() as u64
    );

    // shape_work_bytes > 0 かつ shape_monitored がキャンセルを尊重
    assert!(CubeCodec.shape_work_bytes(FORMAT, raw.len() as u64) > 0);
    let cancel = kura_engine::monitor::CancelFlag::default();
    cancel.cancel();
    let err = CubeCodec
        .shape_monitored(
            &mut Cursor::new(&raw),
            FORMAT,
            &DecodeOptions::default(),
            &Limits::default(),
            &cancel,
        )
        .unwrap_err();
    assert!(matches!(err, EngineError::Canceled), "{err:?}");

    // title バイト長を含む上限超過を拒否
    let tight = Limits {
        max_lut_bytes: lut.entries_byte_len() + raw.len() as u64 + 1,
        ..Limits::default()
    };
    let err = CubeCodec
        .decode(
            &mut Cursor::new(&raw),
            FORMAT,
            &DecodeOptions::default(),
            &tight,
            &NoMonitor,
        )
        .unwrap_err();
    assert!(matches!(err, EngineError::Limit(_)), "{err:?}");
}

#[test]
fn m1_export_prunes_disabled_branches_inherits_primary_icc_and_explains_fixed_root() {
    let engine = Engine::new().unwrap();

    // 非表示テキスト／ピクセルブランチ＋有効 adjust.exposure は書き出し可
    let mut g = Graph::new_single();
    g.nodes.push(kura_engine::doc::Node {
        id: NodeId(0),
        op: "adjust.exposure".into(),
        v: 1,
        params: json!({ "ev": 0.5 }),
        inputs: vec![PortRef::Input { id: InputId(0) }],
        seed: 0,
        enabled: true,
        meta: None,
    });
    g.nodes.push(kura_engine::doc::Node {
        id: NodeId(1),
        op: "image.blank".into(),
        v: 1,
        params: json!({ "width": 8, "height": 8, "format": "rgba8" }),
        inputs: vec![],
        seed: 0,
        enabled: true,
        meta: None,
    });
    g.nodes.push(kura_engine::doc::Node {
        id: NodeId(2),
        op: "layer.blend".into(),
        v: 1,
        params: json!({ "mode": "normal", "opacity": 1.0 }),
        inputs: vec![
            PortRef::Node { id: NodeId(0) },
            PortRef::Node { id: NodeId(1) },
        ],
        seed: 0,
        enabled: false,
        meta: None,
    });
    g.next_id = 3;
    g.outputs[0].from = PortRef::Node { id: NodeId(2) };
    assert_eq!(check_lut_exportable(&g), Ok(()));

    // wcs == None でも primary_icc(DisplayP3) を格子へ引き継いで書き出す
    let warm = InputGen::Lut {
        preset: LutPreset::WarmFilm4,
    }
    .generate()
    .unwrap();
    let warm_src = warm.digest().unwrap();
    let p3_icc = color::standard_icc(ColorSpace::DisplayP3);
    let legacy_g = lut_graph(json!({ "intensity": 100.0, "colorSpace": "srgb" }), None);
    let fixed = BTreeMap::from([(
        InputId(1),
        FingerprintedInput::new(warm.clone(), warm_src).unwrap(),
    )]);
    let cube_p3 = export_graph_to_cube(
        &engine,
        &legacy_g,
        &fixed,
        None,
        Some(&p3_icc),
        17,
        Some("Legacy P3"),
        &NoMonitor,
    )
    .unwrap();
    let cube_srgb = export_graph_to_cube(
        &engine,
        &legacy_g,
        &fixed,
        None,
        None,
        17,
        Some("Legacy sRGB"),
        &NoMonitor,
    )
    .unwrap();
    assert_ne!(cube_p3, cube_srgb);

    // ルートが固定素材のみで主入力のないグラフは input.missing＋分かりやすい理由を返す
    let mut fixed_root = Graph::new_single();
    fixed_root.inputs = vec![kura_engine::doc::InputSlot {
        id: InputId(0),
        role: InputRole::Fixed {
            hash: Digest([0x55; 32]),
        },
        decode: DecodeOptions::default(),
    }];
    assert_eq!(
        check_lut_exportable(&fixed_root),
        Err(vec!["input.missing".to_string()])
    );
    let err = export_graph_to_cube(
        &engine,
        &fixed_root,
        &BTreeMap::new(),
        None,
        None,
        17,
        None,
        &NoMonitor,
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("主画像入力のない構成"),
        "unexpected error: {err}"
    );
}
