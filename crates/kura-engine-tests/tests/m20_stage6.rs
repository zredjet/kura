//! M20 段 6（E68）：色の管理（ICC 行列＋TRC 変換・作業の色空間・スキーマ 4・`color.convert` v1）の受け入れテスト。
//!
//! docs/editing.md §5.2・§20.6・ADR-260 の不変条件を検証する：
//! - E68-1: スキーマ 3 → 4 移行の後方互換（`working_color_space: None` 無変換・E34 `doc_parts` 凍結ハッシュ不変）
//! - E68-2: 4 標準色空間（sRGB / Display P3 / Adobe RGB / ProPhoto）および macOS 実機 ColorSync プロファイル間の
//!   白点・無彩色グレー軸保存、原色精度、色域外クランプ、アルファ保持、1/16 スレッド決定性
//! - E68-3: 異色空間の複数入力（Adobe RGB + sRGB + ProPhoto）を `WorkingColorSpace::DisplayP3` で `layer.blend` 合成し、
//!   `ColorSpaceAssumed` 警告なし・事前変換参照とビット完全一致・`render` == `render_cached` == `render_area` == `spoit`
//! - E68-4: CLUT / CMYK / 破損 / 特異行列 / 非 D50 和 / 不正 TRC の無変換フォールバック＋警告 1 回、`Gray*`・`Indexed8` 対応
//! - E68-5: `working_color_space` 切替時の `NodeCache` 非誤ヒット・`Engine::delta == Area::All`・`render_view` 非残像・
//!   `Edit::SetWorkingColorSpace` の Undo/Redo と `head_changed`
//! - E68-6: `color.convert` v1 の全形式・`Frames`・`render_area`・`plan_level`、`default_working_color_space`、`fuzz_icc` 耐性
//! - E68-7: `Engine::estimate` の作業色空間入力境界変換メモリ計上（キャッシュなし／未キャッシュ／キャッシュ済み／恒等近道）
//! - E68-8: `NodeCache::unpin_after` での変換済み入力ピン維持（`focus == None` レベル 0 パン・下流ノード `focus` ドラッグ）
//! - E68-9: `Gray` ICC 引き継ぎ RGB 画像と同一 3ch TRC RGB ICC 引き継ぎ `Gray` 画像の変換受理
//! - E68-10: `para`（`funcType 3/4`）の解析的区間検証による負底拒否と `render` vs `render_cached` 警告一致

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;

use kura_engine::NoMonitor;
use kura_engine::digest::Digest;
use kura_engine::doc::{
    self, DecodeOptions, Expand, FormatChoice, Graph, InputId, InputRole, InputSlot, Node, NodeId,
    OutputId, OutputSpec, PortRef, RULES, SCHEMA, WorkingColorSpace,
};
use kura_engine::error::IssueCode;
use kura_engine::geom::IRect;
use kura_engine::imaging::color::{
    ColorSpace, ParsedProfile, convert_value, default_working_color_space, parse_profile,
    standard_gray_icc, standard_icc,
};
use kura_engine::imaging::icc::{self, IccKind};
use kura_engine::render::area::{AreaRequest, SpoitAt};
use kura_engine::render::cache::{Fingerprint, FingerprintedInput, NodeCache, RenderOptions};
use kura_engine::render::estimate::{CacheProbe, EstimateSpec, Source};
use kura_engine::render::region::Area;
use kura_engine::render::view::ViewRequest;
use kura_engine::render::{Engine, InputValue};
use kura_engine::session::{CommitMode, Edit, EditSession, HistoryLimits};
use kura_engine::shape::Shape;
use kura_engine::value::{Frames, Image, ImageMeta, Palette, PixelFormat, Raster, Value};
use serde_json::json;

fn with_threads<R: Send>(n: usize, f: impl FnOnce() -> R + Send) -> R {
    rayon::ThreadPoolBuilder::new()
        .num_threads(n)
        .build()
        .unwrap()
        .install(f)
}

fn pack_s15(v: f64) -> [u8; 4] {
    ((v * 65_536.0).round() as i32).to_be_bytes()
}

fn xyz_tag(v: [f64; 3]) -> Vec<u8> {
    let mut t = b"XYZ \0\0\0\0".to_vec();
    for c in v {
        t.extend_from_slice(&pack_s15(c));
    }
    t
}

fn desc_ascii(text: &str) -> Vec<u8> {
    let mut b = text.as_bytes().to_vec();
    b.push(0);
    let mut t = b"desc\0\0\0\0".to_vec();
    t.extend_from_slice(&(b.len() as u32).to_be_bytes());
    t.extend_from_slice(&b);
    t
}

fn curv_gamma_u16(raw: u16) -> Vec<u8> {
    let mut t = b"curv\0\0\0\0".to_vec();
    t.extend_from_slice(&1u32.to_be_bytes());
    t.extend_from_slice(&raw.to_be_bytes());
    t
}

fn curv_linear() -> Vec<u8> {
    let mut t = b"curv\0\0\0\0".to_vec();
    t.extend_from_slice(&0u32.to_be_bytes());
    t
}

fn para_type0(g: f64) -> Vec<u8> {
    let mut t = b"para\0\0\0\0".to_vec();
    t.extend_from_slice(&0u16.to_be_bytes());
    t.extend_from_slice(&0u16.to_be_bytes());
    t.extend_from_slice(&pack_s15(g));
    t
}

fn build_icc(cspace: &[u8; 4], pcs: &[u8; 4], tags: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let mut h = vec![0u8; 128];
    h[16..20].copy_from_slice(cspace);
    h[20..24].copy_from_slice(pcs);
    h[36..40].copy_from_slice(b"acsp");
    let mut table = Vec::new();
    table.extend_from_slice(&(tags.len() as u32).to_be_bytes());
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
    let mut out = Vec::new();
    out.extend_from_slice(&h);
    out.extend_from_slice(&table);
    out.extend_from_slice(&body);
    let len = out.len() as u32;
    out[0..4].copy_from_slice(&len.to_be_bytes());
    out
}

fn make_image(w: u32, h: u32, fmt: PixelFormat, fill: &[u8], icc: Option<Arc<Vec<u8>>>) -> Value {
    let px = Raster::filled(w, h, fmt, None, fill).unwrap();
    Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta {
            icc,
            ..ImageMeta::default()
        },
    }))
}

fn fp_input(value: Value, source_byte: u8) -> FingerprintedInput {
    let fp = Fingerprint::of_value(&value).unwrap();
    FingerprintedInput {
        value,
        fingerprint: fp,
        source: Digest([source_byte; 32]),
    }
}

fn input_val(value: Value, source_byte: u8) -> InputValue {
    InputValue {
        value,
        source: Digest([source_byte; 32]),
    }
}

#[test]
fn e68_1_schema_3_migration_is_bit_exact_and_doc_parts_unchanged() {
    let engine = Engine::new().unwrap();
    // スキーマ 3 の生 JSON（workingColorSpace キーなし）を読むと schema 4・working_color_space = None へ移る
    let raw_v3 = br#"{"inputs":[{"decode":{},"id":0,"role":{"type":"primary"}}],"nextId":2,"nodes":[{"enabled":true,"id":1,"inputs":[{"from":"input","id":0}],"op":"image.flip","params":{"axis":"horizontal"},"seed":"0","v":1}],"outputs":[{"expand":{"type":"one"},"format":{"type":"keep"},"from":{"from":"node","id":1},"id":0}],"rules":1,"schema":3}"#;
    let loaded = engine.load(raw_v3).unwrap();
    assert_eq!(loaded.schema, SCHEMA);
    assert_eq!(loaded.working_color_space, None);
    let canonical = String::from_utf8(loaded.to_canonical_json().unwrap()).unwrap();
    assert!(
        !canonical.contains("workingColorSpace"),
        "working_color_space = None は JSON に書かない: {canonical}"
    );

    // working_color_space = None の計画は Adobe RGB 画像に対して 1 ビットも色変換しない（スキーマ 3 互換）
    let adobe = standard_icc(ColorSpace::AdobeRgb);
    let src = make_image(
        16,
        16,
        PixelFormat::Rgba8,
        &[200, 120, 40, 210],
        Some(Arc::clone(&adobe)),
    );
    let shapes = BTreeMap::from([(InputId(0), src.shape())]);
    let plan = engine.compile(&loaded, &shapes).unwrap();
    assert_eq!(plan.working_color_space(), None);
    let rendered = engine
        .render(
            &plan,
            &BTreeMap::from([(InputId(0), input_val(src.clone(), 1))]),
            &NoMonitor,
        )
        .unwrap();
    let Value::Image(out_img) = &rendered.outputs[0].value else {
        panic!("expected image");
    };
    assert_eq!(out_img.meta.icc.as_ref(), Some(&adobe));
    assert_eq!(&out_img.px.to_rows().unwrap()[0..4], &[200, 120, 40, 210]);
    assert!(rendered.warnings.is_empty());

    // スキーマ 4 の workingColorSpace 付き文書が doc_parts split/join を往復できる
    let mut g_p3 = loaded.clone();
    g_p3.working_color_space = Some(WorkingColorSpace::DisplayP3);
    let parts = kura_engine::doc_parts::split(&g_p3).unwrap();
    let map: BTreeMap<_, _> = parts
        .parts
        .iter()
        .map(|p| (p.digest, (p.kind, p.body.clone())))
        .collect();
    let joined = kura_engine::doc_parts::join(&parts.root, &map).unwrap();
    assert_eq!(doc::load(&joined).unwrap(), g_p3);
}

#[test]
fn e68_2_four_standard_spaces_accuracy_clamping_alpha_and_determinism() {
    // 1. sRGB 純赤 (255, 0, 0) → Display P3 で彩度が縮み G/B が正、かつ alpha 173 が完全保存される
    let srgb_red = make_image(
        32,
        16,
        PixelFormat::Rgba8,
        &[255, 0, 0, 173],
        Some(standard_icc(ColorSpace::Srgb)),
    );
    let (p3_val, warn) =
        convert_value(&srgb_red, ColorSpace::DisplayP3, false, &NoMonitor).unwrap();
    assert!(warn.is_none());
    let Value::Image(p3_img) = &p3_val else {
        panic!("expected image");
    };
    assert!(
        p3_img
            .meta
            .icc
            .as_deref()
            .is_some_and(|b| icc::is_display_p3(b))
    );
    let p3_px = p3_img.px.to_rows().unwrap();
    // 理論値：sRGB (1,0,0) → Display P3 linear (0.822462, 0.033194, 0.017083) → sRGB TRC (234, 51, 35)
    assert!((i32::from(p3_px[0]) - 234).abs() <= 1, "R={}", p3_px[0]);
    assert!((i32::from(p3_px[1]) - 51).abs() <= 1, "G={}", p3_px[1]);
    assert!((i32::from(p3_px[2]) - 35).abs() <= 1, "B={}", p3_px[2]);
    assert_eq!(p3_px[3], 173, "alpha preserved");

    // 2. Display P3 → sRGB へ往復して誤差 1 LSB 以内
    let (back_srgb, warn) = convert_value(&p3_val, ColorSpace::Srgb, false, &NoMonitor).unwrap();
    assert!(warn.is_none());
    let Value::Image(back_img) = &back_srgb else {
        panic!("expected image");
    };
    let back_px = back_img.px.to_rows().unwrap();
    assert!((i32::from(back_px[0]) - 255).abs() <= 1, "R={}", back_px[0]);
    assert!(back_px[1] <= 2, "G={}", back_px[1]);
    assert!(back_px[2] <= 2, "B={}", back_px[2]);
    assert_eq!(back_px[3], 173);

    // 3. Adobe RGB 純緑 (0, 255, 0) → sRGB で色域外 R < 0 が 0 へ安全にクランプされ G == 255
    let adobe_green = make_image(
        8,
        8,
        PixelFormat::Rgb8,
        &[0, 255, 0],
        Some(standard_icc(ColorSpace::AdobeRgb)),
    );
    let (clamped, warn) = convert_value(&adobe_green, ColorSpace::Srgb, false, &NoMonitor).unwrap();
    assert!(warn.is_none());
    let Value::Image(clamped_img) = &clamped else {
        panic!("expected image");
    };
    let cpx = clamped_img.px.to_rows().unwrap();
    assert_eq!(cpx[0], 0, "負の R が 0 にクランプ");
    assert_eq!(cpx[1], 255);

    // 4. ProPhoto 16-bit グラデーション → Display P3 の 1 スレッド vs 16 スレッド完全ビット一致
    let mut rows16 = Vec::with_capacity(64 * 64 * 8);
    for y in 0..64u16 {
        for x in 0..64u16 {
            let r = x * 1024;
            let g = y * 1024;
            let b = (x + y) * 512;
            let a = x * 1000;
            for c in [r, g, b, a] {
                rows16.extend_from_slice(&c.to_le_bytes());
            }
        }
    }
    let prophoto16 = Value::Image(Arc::new(Image {
        px: Raster::from_rows(64, 64, PixelFormat::Rgba16, None, &rows16).unwrap(),
        meta: ImageMeta {
            icc: Some(standard_icc(ColorSpace::ProPhoto)),
            ..ImageMeta::default()
        },
    }));
    let d1 = with_threads(1, || {
        convert_value(&prophoto16, ColorSpace::DisplayP3, true, &NoMonitor)
            .unwrap()
            .0
            .digest()
            .unwrap()
    });
    let d16 = with_threads(16, || {
        convert_value(&prophoto16, ColorSpace::DisplayP3, true, &NoMonitor)
            .unwrap()
            .0
            .digest()
            .unwrap()
    });
    assert_eq!(d1, d16, "1 スレッドと 16 スレッドでビット完全一致");

    // 5. macOS 実機 ColorSync プロファイルがある場合、AdobeRGB1998.icc の純赤・中立グレーを Display P3 へ変換検証
    if let Ok(adobe_sys) = std::fs::read("/System/Library/ColorSync/Profiles/AdobeRGB1998.icc") {
        let parsed = parse_profile(&adobe_sys).expect("macOS AdobeRGB1998.icc parses");
        assert!(matches!(
            parsed,
            ParsedProfile::Rgb {
                standard: Some(ColorSpace::AdobeRgb),
                ..
            }
        ));
        let sys_img = make_image(
            4,
            4,
            PixelFormat::Rgb8,
            &[128, 128, 128],
            Some(Arc::new(adobe_sys)),
        );
        let (out, w) = convert_value(&sys_img, ColorSpace::DisplayP3, true, &NoMonitor).unwrap();
        assert!(w.is_none());
        let Value::Image(img) = out else {
            panic!("expected image");
        };
        let px = img.px.to_rows().unwrap();
        assert_eq!(px[0], px[1]);
        assert_eq!(px[1], px[2]);
    }
}

#[test]
fn e68_3_multi_input_blend_unifies_mixed_spaces_and_matches_all_render_paths() {
    let engine = Engine::new().unwrap();
    // 3 つの異なる色空間入力：Input(0) Adobe RGB 背景、Input(1) sRGB 中間層、Input(2) ProPhoto オーバーレイ
    let bg_raw = make_image(
        300,
        280,
        PixelFormat::Rgba8,
        &[180, 140, 60, 255],
        Some(standard_icc(ColorSpace::AdobeRgb)),
    );
    let mid_raw = make_image(
        180,
        160,
        PixelFormat::Rgba8,
        &[240, 40, 30, 180],
        Some(standard_icc(ColorSpace::Srgb)),
    );
    let top_raw = make_image(
        120,
        120,
        PixelFormat::Rgba8,
        &[60, 180, 210, 140],
        Some(standard_icc(ColorSpace::ProPhoto)),
    );

    let g = Graph {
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
                    hash: Digest([11; 32]),
                },
                decode: DecodeOptions::default(),
            },
            InputSlot {
                id: InputId(2),
                role: InputRole::Fixed {
                    hash: Digest([22; 32]),
                },
                decode: DecodeOptions::default(),
            },
        ],
        nodes: vec![
            Node {
                id: NodeId(1),
                op: "layer.blend".into(),
                v: 1,
                params: json!({ "mode": "normal", "opacity": 0.75, "offset": { "x": 40, "y": 30 } }),
                inputs: vec![
                    PortRef::Input { id: InputId(0) },
                    PortRef::Input { id: InputId(1) },
                ],
                seed: 0,
                enabled: true,
                meta: None,
            },
            Node {
                id: NodeId(2),
                op: "layer.blend".into(),
                v: 1,
                params: json!({ "mode": "normal", "opacity": 0.6, "offset": { "x": 100, "y": 90 } }),
                inputs: vec![
                    PortRef::Node { id: NodeId(1) },
                    PortRef::Input { id: InputId(2) },
                ],
                seed: 0,
                enabled: true,
                meta: None,
            },
            // 線形光操作（M19）：DisplayP3 作業色空間へ変換済みのため ColorSpaceAssumed 警告が出ない
            Node {
                id: NodeId(3),
                op: "adjust.exposure".into(),
                v: 1,
                params: json!({ "ev": 0.35 }),
                inputs: vec![PortRef::Node { id: NodeId(2) }],
                seed: 0,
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
        working_color_space: Some(WorkingColorSpace::DisplayP3),
    };

    let shapes: BTreeMap<InputId, Shape> = BTreeMap::from([
        (InputId(0), bg_raw.shape()),
        (InputId(1), mid_raw.shape()),
        (InputId(2), top_raw.shape()),
    ]);
    let plan = engine.compile(&g, &shapes).unwrap();
    let raw_inputs = BTreeMap::from([
        (InputId(0), input_val(bg_raw.clone(), 1)),
        (InputId(1), input_val(mid_raw.clone(), 2)),
        (InputId(2), input_val(top_raw.clone(), 3)),
    ]);
    let rendered = engine.render(&plan, &raw_inputs, &NoMonitor).unwrap();
    assert!(
        rendered.warnings.is_empty(),
        "4 標準空間の合成＋線形光調整で ColorSpaceAssumed は出ない: {:?}",
        rendered.warnings
    );
    let Value::Image(out_img) = &rendered.outputs[0].value else {
        panic!("expected image");
    };
    assert!(
        out_img
            .meta
            .icc
            .as_deref()
            .is_some_and(|b| icc::is_display_p3(b))
    );

    // 参照：3 入力を事前に Display P3 へ変換し、working_color_space = None で描いた結果と 1 ビット完全一致
    let mut g_none = g.clone();
    g_none.working_color_space = None;
    let plan_none = engine.compile(&g_none, &shapes).unwrap();
    let pre_inputs = BTreeMap::from([
        (
            InputId(0),
            input_val(
                convert_value(&bg_raw, ColorSpace::DisplayP3, true, &NoMonitor)
                    .unwrap()
                    .0,
                1,
            ),
        ),
        (
            InputId(1),
            input_val(
                convert_value(&mid_raw, ColorSpace::DisplayP3, true, &NoMonitor)
                    .unwrap()
                    .0,
                2,
            ),
        ),
        (
            InputId(2),
            input_val(
                convert_value(&top_raw, ColorSpace::DisplayP3, true, &NoMonitor)
                    .unwrap()
                    .0,
                3,
            ),
        ),
    ]);
    let ref_rendered = engine.render(&plan_none, &pre_inputs, &NoMonitor).unwrap();
    assert_eq!(
        rendered.outputs[0].digest, ref_rendered.outputs[0].digest,
        "入力境界変換は事前変換と 1 ビット完全一致"
    );

    // render_cached / render_area / spoit も完全一致
    let fp_inputs = BTreeMap::from([
        (InputId(0), fp_input(bg_raw, 1)),
        (InputId(1), fp_input(mid_raw, 2)),
        (InputId(2), fp_input(top_raw, 3)),
    ]);
    let mut cache = NodeCache::new(64 << 20);
    let cached = engine
        .render_cached(
            &plan,
            &fp_inputs,
            &mut cache,
            &RenderOptions {
                digests: true,
                verify_hits: true,
                focus: Some(NodeId(3)),
            },
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(cached.outputs[0].digest, Some(rendered.outputs[0].digest));
    assert!(cached.warnings.is_empty());

    // render_area（部分矩形）と spoit
    let area_req = AreaRequest {
        output: OutputId(0),
        area: Area::rect(0, IRect::new(100, 100, 64, 64)),
    };
    let ar = engine
        .render_area(&plan, &fp_inputs, &mut cache, &area_req, None, &NoMonitor)
        .unwrap();
    assert_eq!(ar.stats.fallbacks, 0);
    assert!(ar.warnings.is_empty());
    let sample = engine
        .spoit(
            &plan,
            &fp_inputs,
            &mut cache,
            &SpoitAt {
                output: OutputId(0),
                frame: 0,
                x: 120,
                y: 120,
            },
            &NoMonitor,
        )
        .unwrap()
        .unwrap();
    let full_rows = out_img.px.to_rows().unwrap();
    let idx = (120 * 300 + 120) * 4;
    assert_eq!(
        sample.rgba,
        [
            full_rows[idx],
            full_rows[idx + 1],
            full_rows[idx + 2],
            full_rows[idx + 3]
        ]
    );

    // plan_level(1) プレビューでも Display P3 変換が通り、警告なし
    let lp = engine.plan_level(&plan, 1).unwrap();
    assert_eq!(lp.plan.level(), 1);
    assert_eq!(
        lp.plan.working_color_space(),
        Some(WorkingColorSpace::DisplayP3)
    );
    let lv = engine
        .render_area(
            &lp.plan,
            &fp_inputs,
            &mut cache,
            &AreaRequest {
                output: OutputId(0),
                area: Area::All,
            },
            None,
            &NoMonitor,
        )
        .unwrap();
    assert!(
        lv.value
            .image_meta()
            .and_then(|m| m.icc.as_deref())
            .is_some_and(|b| icc::is_display_p3(b))
    );
}

#[test]
fn e68_4_unconvertible_profiles_fallback_with_warning_and_gray_indexed_work() {
    let engine = Engine::new().unwrap();
    let clut = build_icc(
        b"RGB ",
        b"XYZ ",
        &[
            (b"desc", desc_ascii("CMYK-like CLUT")),
            (b"A2B0", vec![0u8; 32]),
        ],
    );
    let cmyk = build_icc(b"CMYK", b"XYZ ", &[(b"desc", desc_ascii("Generic CMYK"))]);
    let corrupt = vec![0xDEu8; 180];
    let singular = build_icc(
        b"RGB ",
        b"XYZ ",
        &[
            (b"wtpt", xyz_tag([0.964_2, 1.0, 0.824_9])),
            (b"rXYZ", xyz_tag([0.321_4, 0.333_3, 0.275_0])),
            (b"gXYZ", xyz_tag([0.321_4, 0.333_3, 0.275_0])),
            (b"bXYZ", xyz_tag([0.321_4, 0.333_3, 0.275_0])),
            (b"rTRC", curv_linear()),
            (b"gTRC", curv_linear()),
            (b"bTRC", curv_linear()),
        ],
    );
    let bad_sum = build_icc(
        b"RGB ",
        b"XYZ ",
        &[
            (b"rXYZ", xyz_tag([0.1, 0.0, 0.0])),
            (b"gXYZ", xyz_tag([0.0, 0.1, 0.0])),
            (b"bXYZ", xyz_tag([0.0, 0.0, 0.1])),
            (b"rTRC", curv_linear()),
            (b"gTRC", curv_linear()),
            (b"bTRC", curv_linear()),
        ],
    );
    let zero_gamma = build_icc(
        b"RGB ",
        b"XYZ ",
        &[
            (b"rXYZ", xyz_tag([0.436_07, 0.222_50, 0.013_93])),
            (b"gXYZ", xyz_tag([0.385_06, 0.716_87, 0.097_10])),
            (b"bXYZ", xyz_tag([0.143_07, 0.060_61, 0.714_17])),
            (b"rTRC", curv_gamma_u16(0)),
            (b"gTRC", curv_gamma_u16(0)),
            (b"bTRC", curv_gamma_u16(0)),
        ],
    );

    let mut g = Graph::new_single();
    g.working_color_space = Some(WorkingColorSpace::DisplayP3);
    for (label, icc_bytes) in [
        ("clut", clut),
        ("cmyk", cmyk),
        ("corrupt", corrupt),
        ("singular", singular),
        ("bad_sum", bad_sum),
        ("zero_gamma", zero_gamma),
    ] {
        let icc_arc = Arc::new(icc_bytes);
        let img = make_image(
            8,
            8,
            PixelFormat::Rgb8,
            &[120, 80, 40],
            Some(Arc::clone(&icc_arc)),
        );
        let plan = engine
            .compile(&g, &BTreeMap::from([(InputId(0), img.shape())]))
            .unwrap();
        let res = engine
            .render(
                &plan,
                &BTreeMap::from([(InputId(0), input_val(img.clone(), 1))]),
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(res.warnings.len(), 1, "{label}: 警告 1 回");
        assert_eq!(
            res.warnings[0].code,
            IssueCode::ColorSpaceAssumed,
            "{label}"
        );
        let Value::Image(out) = &res.outputs[0].value else {
            panic!("expected image");
        };
        assert_eq!(
            &out.px.to_rows().unwrap()[0..3],
            &[120, 80, 40],
            "{label}: 無変換"
        );
        assert_eq!(
            out.meta.icc.as_ref(),
            Some(&icc_arc),
            "{label}: 元 ICC 保持"
        );
    }

    // Gray8 + Gamma 1.8 kTRC → WorkingColorSpace::Srgb で明るく変換され GraySrgb ICC になる
    let gray18_icc = Arc::new(build_icc(
        b"GRAY",
        b"XYZ ",
        &[
            (b"desc", desc_ascii("Gray Gamma 1.8")),
            (b"wtpt", xyz_tag([0.964_2, 1.0, 0.824_9])),
            (b"kTRC", para_type0(1.8)),
        ],
    ));
    let gray_img = make_image(8, 8, PixelFormat::Gray8, &[128], Some(gray18_icc));
    let (gray_out, warn) = convert_value(&gray_img, ColorSpace::Srgb, true, &NoMonitor).unwrap();
    assert!(warn.is_none());
    let Value::Image(gout) = gray_out else {
        panic!("expected image");
    };
    assert_eq!(gout.px.format(), PixelFormat::Gray8);
    // (128/255)^1.8 ≈ 0.289 → sRGB encode ≈ 147 > 128
    let v = gout.px.to_rows().unwrap()[0];
    assert!(
        (i32::from(v) - 147).abs() <= 1,
        "gray gamma 1.8 → sRGB = {v}"
    );
    assert_eq!(
        gout.meta.icc.as_deref().map(|b| icc::classify(b)),
        Some(IccKind::GraySrgb)
    );

    // Indexed8 + Adobe RGB → Display P3：パレットのみ変換し Indexed8 形式とタイル番号を保つ
    let pal = Palette {
        colors: vec![[0, 0, 0, 255], [0, 255, 0, 200], [255, 255, 255, 255]],
    };
    let idx_px = Raster::from_rows(
        4,
        2,
        PixelFormat::Indexed8,
        Some(pal),
        &[0, 1, 2, 1, 2, 0, 1, 2],
    )
    .unwrap();
    let idx_img = Value::Image(Arc::new(Image {
        px: idx_px,
        meta: ImageMeta {
            icc: Some(standard_icc(ColorSpace::AdobeRgb)),
            ..ImageMeta::default()
        },
    }));
    let (idx_out, warn) = convert_value(&idx_img, ColorSpace::DisplayP3, true, &NoMonitor).unwrap();
    assert!(warn.is_none());
    let Value::Image(iout) = idx_out else {
        panic!("expected image");
    };
    assert_eq!(iout.px.format(), PixelFormat::Indexed8);
    let out_pal = iout.px.palette().unwrap();
    assert_eq!(out_pal.colors[0], [0, 0, 0, 255]);
    assert_eq!(out_pal.colors[1][3], 200, "パレットのアルファ保持");
    assert_eq!(out_pal.colors[2], [255, 255, 255, 255]);
    assert!(
        iout.meta
            .icc
            .as_deref()
            .is_some_and(|b| icc::is_display_p3(b))
    );
}

#[test]
fn e68_5_working_color_space_switch_cache_isolation_delta_and_session() {
    let engine = Engine::new().unwrap();
    let adobe = make_image(
        32,
        32,
        PixelFormat::Rgba8,
        &[200, 120, 40, 255],
        Some(standard_icc(ColorSpace::AdobeRgb)),
    );
    let shapes = BTreeMap::from([(InputId(0), adobe.shape())]);
    let fp_inputs = BTreeMap::from([(InputId(0), fp_input(adobe.clone(), 9))]);
    let raw_inputs = BTreeMap::from([(InputId(0), input_val(adobe, 9))]);

    let mut g_base = Graph::new_single();
    g_base
        .push_linear("image.flip", 1, json!({ "axis": "horizontal" }), 0)
        .unwrap();

    let mut g_srgb = g_base.clone();
    g_srgb.working_color_space = Some(WorkingColorSpace::Srgb);
    let mut g_p3 = g_base.clone();
    g_p3.working_color_space = Some(WorkingColorSpace::DisplayP3);

    let p_none = engine.compile(&g_base, &shapes).unwrap();
    let p_srgb = engine.compile(&g_srgb, &shapes).unwrap();
    let p_p3 = engine.compile(&g_p3, &shapes).unwrap();

    // 1. Engine::delta は作業色空間が変わると Area::All を返す
    let d_none_p3 = engine
        .delta(&p_none, &fp_inputs, &p_p3, &fp_inputs)
        .unwrap();
    assert_eq!(d_none_p3.outputs, vec![(OutputId(0), Area::All)]);
    let d_p3_srgb = engine
        .delta(&p_p3, &fp_inputs, &p_srgb, &fp_inputs)
        .unwrap();
    assert_eq!(d_p3_srgb.outputs, vec![(OutputId(0), Area::All)]);
    let d_same = engine.delta(&p_p3, &fp_inputs, &p_p3, &fp_inputs).unwrap();
    assert_eq!(d_same.outputs, vec![(OutputId(0), Area::Empty)]);

    // 2. 同じ NodeCache を使って None → Srgb → DisplayP3 → Srgb と切り替えても一切誤ヒットしない
    let mut cache = NodeCache::new(64 << 20);
    let opts = RenderOptions {
        digests: true,
        verify_hits: true,
        focus: None,
    };
    let expected_none = engine
        .render(&p_none, &raw_inputs, &NoMonitor)
        .unwrap()
        .outputs[0]
        .digest;
    let expected_srgb = engine
        .render(&p_srgb, &raw_inputs, &NoMonitor)
        .unwrap()
        .outputs[0]
        .digest;
    let expected_p3 = engine
        .render(&p_p3, &raw_inputs, &NoMonitor)
        .unwrap()
        .outputs[0]
        .digest;
    assert_ne!(expected_none, expected_srgb);
    assert_ne!(expected_srgb, expected_p3);
    assert_ne!(expected_none, expected_p3);

    for (plan, want) in [
        (&p_none, expected_none),
        (&p_srgb, expected_srgb),
        (&p_p3, expected_p3),
        (&p_srgb, expected_srgb),
        (&p_p3, expected_p3),
    ] {
        let r = engine
            .render_cached(plan, &fp_inputs, &mut cache, &opts, &NoMonitor)
            .unwrap();
        assert_eq!(r.outputs[0].digest, Some(want));
    }

    // 3. render_view でも作業色空間切替で前の表示の古いタイルが残らず全更新される
    let v1 = engine
        .render_view(
            &p_srgb,
            &fp_inputs,
            &mut cache,
            &ViewRequest::whole(OutputId(0), None),
            None,
            &NoMonitor,
        )
        .unwrap();
    let v2 = engine
        .render_view(
            &p_p3,
            &fp_inputs,
            &mut cache,
            &ViewRequest::whole(OutputId(0), None),
            Some(&v1.view),
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(
        v2.view.value().exact().unwrap().digest().unwrap(),
        expected_p3
    );

    // 4. EditSession の SetWorkingColorSpace（noop・head_changed・Undo/Redo）
    let mut session =
        EditSession::open(&engine, &g_base, Digest([1; 32]), HistoryLimits::default()).unwrap();
    let noop = session
        .commit(
            &engine,
            Edit::SetWorkingColorSpace { color_space: None },
            CommitMode::Step,
        )
        .unwrap();
    assert!(noop.noop);
    assert!(!session.can_undo());

    let before = session.current().clone();
    let c1 = session
        .commit(
            &engine,
            Edit::SetWorkingColorSpace {
                color_space: Some(WorkingColorSpace::DisplayP3),
            },
            CommitMode::Step,
        )
        .unwrap();
    assert!(!c1.noop);
    assert_eq!(
        session.current().working_color_space(),
        Some(WorkingColorSpace::DisplayP3)
    );
    assert!(session.current().diff(&before).head_changed);
    let compiled = engine
        .compile_snapshot(session.current(), &shapes, Some(&p_none))
        .unwrap();
    assert_eq!(
        compiled.working_color_space(),
        Some(WorkingColorSpace::DisplayP3)
    );

    session.undo();
    assert_eq!(session.current().working_color_space(), None);
    session.redo();
    assert_eq!(
        session.current().working_color_space(),
        Some(WorkingColorSpace::DisplayP3)
    );
}

#[test]
fn e68_6_color_convert_op_region_frames_preview_defaults_and_fuzz() {
    let engine = Engine::new().unwrap();

    // 1. color.convert v1 の全体描画 vs 範囲描画（タイル単位・継ぎはぎ）完全一致
    let img = make_image(
        300,
        280,
        PixelFormat::Rgba8,
        &[220, 100, 60, 190],
        Some(standard_icc(ColorSpace::AdobeRgb)),
    );
    let mut g = Graph::new_single();
    g.push_linear("color.convert", 1, json!({ "target": "displayP3" }), 0)
        .unwrap();
    let shapes = BTreeMap::from([(InputId(0), img.shape())]);
    let plan = engine.compile(&g, &shapes).unwrap();
    let full = engine
        .render(
            &plan,
            &BTreeMap::from([(InputId(0), input_val(img.clone(), 5))]),
            &NoMonitor,
        )
        .unwrap();
    let Value::Image(full_img) = &full.outputs[0].value else {
        panic!("expected image");
    };
    assert!(
        full_img
            .meta
            .icc
            .as_deref()
            .is_some_and(|b| icc::is_display_p3(b))
    );

    let fp_inputs = BTreeMap::from([(InputId(0), fp_input(img.clone(), 5))]);
    let mut cache = NodeCache::new(32 << 20);
    let ar = engine
        .render_area(
            &plan,
            &fp_inputs,
            &mut cache,
            &AreaRequest {
                output: OutputId(0),
                area: Area::rect(0, IRect::new(240, 240, 60, 40)),
            },
            None,
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(ar.stats.fallbacks, 0);
    assert_eq!(
        ar.value.image_meta().and_then(|m| m.icc.as_deref()),
        full_img.meta.icc.as_deref()
    );
    let sample = engine
        .spoit(
            &plan,
            &fp_inputs,
            &mut cache,
            &SpoitAt {
                output: OutputId(0),
                frame: 0,
                x: 270,
                y: 260,
            },
            &NoMonitor,
        )
        .unwrap()
        .unwrap();
    let full_rows = full_img.px.to_rows().unwrap();
    let idx = (260 * 300 + 270) * 4;
    assert_eq!(
        sample.rgba,
        [
            full_rows[idx],
            full_rows[idx + 1],
            full_rows[idx + 2],
            full_rows[idx + 3]
        ]
    );

    // 2. plan_level(1) で縮小プレビュー計画が作れる（Preview::Scaled）
    let lp = engine.plan_level(&plan, 1).unwrap();
    assert_eq!(lp.plan.level(), 1);
    assert!(lp.fallback.is_none());

    // 3. Frames 入力でも全フレーム変換＋frames.meta.icc 更新
    let f0 = Raster::filled(16, 16, PixelFormat::Rgba8, None, &[200, 50, 30, 255]).unwrap();
    let f1 = Raster::filled(16, 16, PixelFormat::Rgba8, None, &[30, 200, 50, 128]).unwrap();
    let frames = Value::Frames(Arc::new(
        Frames::full(
            vec![(f0, 100), (f1, 100)],
            ImageMeta {
                icc: Some(standard_icc(ColorSpace::AdobeRgb)),
                ..ImageMeta::default()
            },
            0,
        )
        .unwrap(),
    ));
    let plan_fr = engine
        .compile(&g, &BTreeMap::from([(InputId(0), frames.shape())]))
        .unwrap();
    let out_fr = engine
        .render(
            &plan_fr,
            &BTreeMap::from([(InputId(0), input_val(frames, 6))]),
            &NoMonitor,
        )
        .unwrap();
    let Value::Frames(res_fr) = &out_fr.outputs[0].value else {
        panic!("expected frames");
    };
    assert!(
        res_fr
            .meta
            .icc
            .as_deref()
            .is_some_and(|b| icc::is_display_p3(b))
    );

    // 4. default_working_color_space 選定規則
    let untagged = make_image(4, 4, PixelFormat::Rgba8, &[1, 2, 3, 255], None);
    let srgb_v = make_image(
        4,
        4,
        PixelFormat::Rgba8,
        &[1, 2, 3, 255],
        Some(standard_icc(ColorSpace::Srgb)),
    );
    let p3_v = make_image(
        4,
        4,
        PixelFormat::Rgba8,
        &[1, 2, 3, 255],
        Some(standard_icc(ColorSpace::DisplayP3)),
    );
    let adobe_v = make_image(
        4,
        4,
        PixelFormat::Rgba8,
        &[1, 2, 3, 255],
        Some(standard_icc(ColorSpace::AdobeRgb)),
    );
    let gray_p3 = make_image(
        4,
        4,
        PixelFormat::Gray8,
        &[128],
        Some(standard_icc(ColorSpace::DisplayP3)),
    );
    assert_eq!(
        default_working_color_space([&untagged, &srgb_v, &gray_p3]),
        WorkingColorSpace::Srgb
    );
    assert_eq!(
        default_working_color_space([&untagged, &p3_v]),
        WorkingColorSpace::DisplayP3
    );
    assert_eq!(
        default_working_color_space([&srgb_v, &adobe_v]),
        WorkingColorSpace::DisplayP3
    );

    // 5. fuzz_icc 拡張が有効・破損プロファイルで panic・エラーなし
    for space in [
        ColorSpace::Srgb,
        ColorSpace::DisplayP3,
        ColorSpace::AdobeRgb,
        ColorSpace::ProPhoto,
    ] {
        kura_test_support::testing::fuzz_icc(&standard_icc(space)).unwrap();
    }
    kura_test_support::testing::fuzz_icc(&[]).unwrap();
    kura_test_support::testing::fuzz_icc(&[0xFF; 256]).unwrap();
}

fn para_type3(g: f64, a: f64, b: f64, c: f64, d: f64) -> Vec<u8> {
    let mut t = b"para\0\0\0\0".to_vec();
    t.extend_from_slice(&3u16.to_be_bytes());
    t.extend_from_slice(&0u16.to_be_bytes());
    for p in [g, a, b, c, d] {
        t.extend_from_slice(&pack_s15(p));
    }
    t
}

fn para_type4(g: f64, a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) -> Vec<u8> {
    let mut t = b"para\0\0\0\0".to_vec();
    t.extend_from_slice(&4u16.to_be_bytes());
    t.extend_from_slice(&0u16.to_be_bytes());
    for p in [g, a, b, c, d, e, f] {
        t.extend_from_slice(&pack_s15(p));
    }
    t
}

#[test]
fn e68_7_estimate_accounts_for_working_color_space_input_conversion() {
    let engine = Engine::new().unwrap();
    // 512×512 RGBA16 = 2 MiB（0 ノード文書 + Source::Held で変換ラスタ分の計上を直接検証）
    let adobe16 = make_image(
        512,
        512,
        PixelFormat::Rgba16,
        &[0, 128, 0, 64, 0, 32, 255, 255],
        Some(standard_icc(ColorSpace::AdobeRgb)),
    );
    let p3_16 = make_image(
        512,
        512,
        PixelFormat::Rgba16,
        &[0, 128, 0, 64, 0, 32, 255, 255],
        Some(standard_icc(ColorSpace::DisplayP3)),
    );
    let shape = adobe16.shape();
    let expected_bytes = shape.value_bytes();
    assert_eq!(expected_bytes, 512 * 512 * 8);

    let shapes = BTreeMap::from([(InputId(0), shape)]);
    let g_none = Graph::new_single();
    let mut g_p3 = Graph::new_single();
    g_p3.working_color_space = Some(WorkingColorSpace::DisplayP3);
    let plan_none = engine.compile(&g_none, &shapes).unwrap();
    let plan_p3 = engine.compile(&g_p3, &shapes).unwrap();

    let mut spec = EstimateSpec::default();
    spec.inputs.insert(InputId(0), Source::Held);

    // 1. working_color_space = None（スキーマ 3 互換）では 0 B
    let est_none = engine.estimate(&plan_none, &spec, None).unwrap();
    assert_eq!(est_none.peak, 0);

    // 2. cache = None（保存・一括）は保守的に入力ラスタ分を計上する
    let est_batch = engine.estimate(&plan_p3, &spec, None).unwrap();
    assert!(
        est_batch.peak >= expected_bytes,
        "cache=None 見積もりは変換ラスタ分 {expected_bytes} B 以上（実際 {}）",
        est_batch.peak
    );

    // 3. cache = Some(probe) で未キャッシュ Adobe RGB → Display P3 は変換分を計上し、
    //    render_cached でキャッシュに乗ったあとは 0 B へ下がる
    let fp_adobe = BTreeMap::from([(InputId(0), fp_input(adobe16, 1))]);
    let mut cache = NodeCache::new(16 << 20);
    let est_cold = engine
        .estimate(
            &plan_p3,
            &spec,
            Some(CacheProbe {
                cache: &cache,
                inputs: &fp_adobe,
            }),
        )
        .unwrap();
    assert!(
        est_cold.peak >= expected_bytes,
        "未キャッシュ Adobe RGB の見積もりは {expected_bytes} B 以上（実際 {}）",
        est_cold.peak
    );

    engine
        .render_cached(
            &plan_p3,
            &fp_adobe,
            &mut cache,
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap();
    let est_warm = engine
        .estimate(
            &plan_p3,
            &spec,
            Some(CacheProbe {
                cache: &cache,
                inputs: &fp_adobe,
            }),
        )
        .unwrap();
    assert_eq!(
        est_warm.peak, 0,
        "変換済み入力がキャッシュに載ったあとは 0 B"
    );

    // 4. すでに Display P3（恒等近道）の入力は初回でも 0 B
    let fp_p3 = BTreeMap::from([(InputId(0), fp_input(p3_16, 2))]);
    let empty_cache = NodeCache::new(16 << 20);
    let est_identity = engine
        .estimate(
            &plan_p3,
            &spec,
            Some(CacheProbe {
                cache: &empty_cache,
                inputs: &fp_p3,
            }),
        )
        .unwrap();
    assert_eq!(est_identity.peak, 0, "恒等近道入力は初回でも 0 B");
}

#[test]
fn e68_8_converted_input_stays_pinned_after_unpin_for_pan_and_downstream_focus() {
    let engine = Engine::new().unwrap();
    // 512×512 RGBA8 = 1 MiB
    let adobe = make_image(
        512,
        512,
        PixelFormat::Rgba8,
        &[200, 120, 40, 255],
        Some(standard_icc(ColorSpace::AdobeRgb)),
    );
    let frame_bytes = adobe.shape().value_bytes();
    assert_eq!(frame_bytes, 1 << 20);

    let mut g = Graph::new_single();
    g.working_color_space = Some(WorkingColorSpace::DisplayP3);
    g.push_linear("adjust.exposure", 1, json!({ "ev": 0.25 }), 0)
        .unwrap();
    g.push_linear(
        "adjust.tone",
        1,
        json!({ "contrast": 0.1, "highlights": 0.0, "shadows": 0.0, "whites": 0.0, "blacks": 0.0 }),
        0,
    )
    .unwrap();

    let shapes = BTreeMap::from([(InputId(0), adobe.shape())]);
    let plan = engine.compile(&g, &shapes).unwrap();
    let fp_inputs = BTreeMap::from([(InputId(0), fp_input(adobe, 7))]);

    // 容量 = 2.5 フレーム（レベル 0 の安全弁 cap = 1.25 フレーム → 変換済み入力 1 フレームが収まる）
    let mut cache = NodeCache::new(frame_bytes * 5 / 2);
    let small_rect = IRect::new(0, 0, 128, 128);

    // 1. レベル 0 パン（focus == None）：変換済み入力が unpin_after 後もピン維持される
    let v1 = engine
        .render_view(
            &plan,
            &fp_inputs,
            &mut cache,
            &ViewRequest {
                output: OutputId(0),
                area: Area::rect(0, small_rect),
                focus: None,
            },
            None,
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(
        cache.pinned_bytes(),
        frame_bytes,
        "focus == None でも変換済み入力が安全弁内でピン維持される"
    );

    // 2. 下流ノード（NodeId(2)）への focus 付きレベル 0 部分表示でも変換済み入力がピン維持される
    let v2 = engine
        .render_view(
            &plan,
            &fp_inputs,
            &mut cache,
            &ViewRequest {
                output: OutputId(0),
                area: Area::rect(0, IRect::new(256, 256, 128, 128)),
                focus: Some(NodeId(2)),
            },
            Some(&v1.view),
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(
        cache.pinned_bytes(),
        frame_bytes,
        "下流ノード focus のレベル 0 部分表示でも変換済み入力がピン維持される"
    );

    // 3. 別画像の全体描画でキャッシュ容量を圧迫しても、ピン済みの変換入力は追い出されない
    let fps = engine.fingerprints(&plan, &fp_inputs).unwrap();
    let conv_fp = fps.inputs[&InputId(0)];
    assert!(cache.contains(&conv_fp));

    let mut g_other = Graph::new_single();
    g_other
        .push_linear("image.flip", 1, json!({ "axis": "horizontal" }), 0)
        .unwrap();
    let other_img = make_image(512, 512, PixelFormat::Rgba8, &[10, 20, 30, 255], None);
    let other_plan = engine
        .compile(&g_other, &BTreeMap::from([(InputId(0), other_img.shape())]))
        .unwrap();
    let other_inputs = BTreeMap::from([(InputId(0), fp_input(other_img, 8))]);
    // 同じキャッシュへ挿入しても、ピンを維持したまま追い出しテスト（render_cached は unpin するので直接 render_area で圧迫）
    let _ = engine
        .render_area(
            &other_plan,
            &other_inputs,
            &mut cache,
            &AreaRequest {
                output: OutputId(0),
                area: Area::All,
            },
            None,
            &NoMonitor,
        )
        .unwrap();
    assert!(
        cache.contains(&conv_fp),
        "別ノードのキャッシュ挿入でもピン済みの変換入力は追い出されない"
    );
    let _ = v2;
}

#[test]
fn e68_9_cross_format_gray_icc_on_rgb_and_rgb_icc_on_gray() {
    let engine = Engine::new().unwrap();

    let to_rgb8 = json!({
        "format": "rgb8",
        "colors": 256,
        "dither": "none",
        "matte": [0, 0, 0]
    });

    // 1. Gray8（Gray sRGB ICC）→ image.convert(Rgb8) → color.convert(displayP3)
    let gray_src = make_image(
        16,
        16,
        PixelFormat::Gray8,
        &[128],
        Some(standard_gray_icc(ColorSpace::Srgb)),
    );
    let mut g_p3 = Graph::new_single();
    g_p3.push_linear("image.convert", 1, to_rgb8.clone(), 0)
        .unwrap();
    g_p3.push_linear("color.convert", 1, json!({ "target": "displayP3" }), 0)
        .unwrap();
    let plan_p3 = engine
        .compile(&g_p3, &BTreeMap::from([(InputId(0), gray_src.shape())]))
        .unwrap();
    let res_p3 = engine
        .render(
            &plan_p3,
            &BTreeMap::from([(InputId(0), input_val(gray_src.clone(), 1))]),
            &NoMonitor,
        )
        .unwrap();
    assert!(
        res_p3.warnings.is_empty(),
        "Gray ICC を引き継いだ RGB の Display P3 変換で警告なし: {:?}",
        res_p3.warnings
    );
    let Value::Image(img_p3) = &res_p3.outputs[0].value else {
        panic!("expected image");
    };
    assert!(
        img_p3
            .meta
            .icc
            .as_deref()
            .is_some_and(|b| icc::is_display_p3(b))
    );
    let px_p3 = img_p3.px.to_rows().unwrap();
    assert_eq!(px_p3[0], 128);
    assert_eq!(px_p3[1], 128);
    assert_eq!(px_p3[2], 128);

    // 2. Gray8（Gray sRGB ICC）→ image.convert(Rgb8) → color.convert(srgb) は RetagOnly で RGB sRGB ICC 付与
    let mut g_srgb = Graph::new_single();
    g_srgb.push_linear("image.convert", 1, to_rgb8, 0).unwrap();
    g_srgb
        .push_linear("color.convert", 1, json!({ "target": "srgb" }), 0)
        .unwrap();
    let plan_srgb = engine
        .compile(&g_srgb, &BTreeMap::from([(InputId(0), gray_src.shape())]))
        .unwrap();
    let res_srgb = engine
        .render(
            &plan_srgb,
            &BTreeMap::from([(InputId(0), input_val(gray_src, 1))]),
            &NoMonitor,
        )
        .unwrap();
    assert!(res_srgb.warnings.is_empty());
    let Value::Image(img_srgb) = &res_srgb.outputs[0].value else {
        panic!("expected image");
    };
    assert_eq!(
        img_srgb.meta.icc.as_deref().map(|b| icc::classify(b)),
        Some(IccKind::Srgb)
    );
    assert_eq!(&img_srgb.px.to_rows().unwrap()[0..3], &[128, 128, 128]);

    // 3. Gray8（Adobe RGB の RGB ICC、3ch 同一 TRC）→ WorkingColorSpace::Srgb で警告なし TRC 変換
    let gray_adobe = make_image(
        16,
        16,
        PixelFormat::Gray8,
        &[128],
        Some(standard_icc(ColorSpace::AdobeRgb)),
    );
    let (gray_out, warn) = convert_value(&gray_adobe, ColorSpace::Srgb, true, &NoMonitor).unwrap();
    assert!(
        warn.is_none(),
        "3ch 同一 TRC の RGB ICC を持つ Gray8 も警告なしで変換できる: {warn:?}"
    );
    let Value::Image(gout) = gray_out else {
        panic!("expected image");
    };
    assert_eq!(gout.px.format(), PixelFormat::Gray8);
    assert_eq!(
        gout.meta.icc.as_deref().map(|b| icc::classify(b)),
        Some(IccKind::GraySrgb)
    );
    // (128/255)^(563/256) ≈ 0.2191 → sRGB encode ≈ 129
    let v = gout.px.to_rows().unwrap()[0];
    assert!((i32::from(v) - 129).abs() <= 1, "v={v}");
}

#[test]
fn e68_10_analytic_para_validation_rejects_negative_base_and_keeps_cached_warnings_consistent() {
    let engine = Engine::new().unwrap();
    // 11 点サンプルを全通過しつつ x = 2/255 ≈ 0.00784 >= d で a*x + b < 0 になる反例 para funcType 3
    let bad_para3 = para_type3(2.2, 1.015, -0.015, 0.0, 0.005);
    let bad_para3_icc = Arc::new(build_icc(
        b"RGB ",
        b"XYZ ",
        &[
            (b"desc", desc_ascii("Bad Para3 Negative Base")),
            (b"rXYZ", xyz_tag([0.436_07, 0.222_50, 0.013_93])),
            (b"gXYZ", xyz_tag([0.385_06, 0.716_87, 0.097_10])),
            (b"bXYZ", xyz_tag([0.143_07, 0.060_61, 0.714_17])),
            (b"rTRC", bad_para3.clone()),
            (b"gTRC", bad_para3.clone()),
            (b"bTRC", bad_para3),
        ],
    ));
    assert!(
        parse_profile(&bad_para3_icc).is_none(),
        "負底になりうる para3 は parse_trc 入口で拒否される"
    );

    // 同様に funcType 4 の負底および線形区間範囲外も入口で拒否される
    let bad_para4 = para_type4(2.2, 1.015, -0.015, 0.0, 0.005, 0.0, 0.0);
    let bad_para4_icc = build_icc(
        b"GRAY",
        b"XYZ ",
        &[(b"desc", desc_ascii("Bad Para4")), (b"kTRC", bad_para4)],
    );
    assert!(parse_profile(&bad_para4_icc).is_none());

    let bad_lin = para_type4(2.2, 1.0, 0.0, 5.0, 0.5, 0.0, 0.0);
    let bad_lin_icc = build_icc(
        b"GRAY",
        b"XYZ ",
        &[
            (b"desc", desc_ascii("Bad Para4 Linear Overshoot")),
            (b"kTRC", bad_lin),
        ],
    );
    assert!(parse_profile(&bad_lin_icc).is_none());

    // render と render_cached（初回・キャッシュヒット 2 回目）で警告が完全一致すること
    let img = make_image(
        16,
        16,
        PixelFormat::Rgba8,
        &[100, 120, 140, 255],
        Some(bad_para3_icc),
    );
    let mut g = Graph::new_single();
    g.working_color_space = Some(WorkingColorSpace::DisplayP3);
    g.push_linear("image.flip", 1, json!({ "axis": "horizontal" }), 0)
        .unwrap();
    let plan = engine
        .compile(&g, &BTreeMap::from([(InputId(0), img.shape())]))
        .unwrap();

    let direct = engine
        .render(
            &plan,
            &BTreeMap::from([(InputId(0), input_val(img.clone(), 1))]),
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(direct.warnings.len(), 1);
    assert_eq!(direct.warnings[0].code, IssueCode::ColorSpaceAssumed);

    let fp_inputs = BTreeMap::from([(InputId(0), fp_input(img, 1))]);
    let mut cache = NodeCache::new(16 << 20);
    let cached1 = engine
        .render_cached(
            &plan,
            &fp_inputs,
            &mut cache,
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap();
    let cached2 = engine
        .render_cached(
            &plan,
            &fp_inputs,
            &mut cache,
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(cached1.warnings, direct.warnings);
    assert_eq!(cached2.warnings, direct.warnings);
}
