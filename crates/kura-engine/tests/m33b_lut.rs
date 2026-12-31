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
    DecodeOptions, Graph, InputId, InputRole, InputSlot, PortRef, WorkingColorSpace,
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
use kura_engine::testing::region::{corrupt_outside, only_tiles};
use kura_engine::value::{Image, ImageMeta, Lut3d, PixelFormat, Raster, Value};
use kura_engine::{Digest, EngineError, IssueCode};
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
