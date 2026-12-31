//! M25 段 1 受け入れテスト E86（docs/editing.md §17 E86・§25.1・§25.2）。
//!
//! - `Value::Font` / `Shape::Font` / `Limits::max_font_bytes` / `Value::chunks` / `imaging::color` 素通し
//! - `FontCodec`（`font-kura-dec/1`：TTF / OTF / TTC / WOFF 1.0 決定的展開・WOFF2 / `sbix` 非対応拒否・展開爆弾拒否・中止）
//! - `text.render` v1（空ガード・`GSUB(liga, vert, vrt2)`・`GPOS(kern)`・IVS・補助面・TTC face 切替・フォールバック・
//!   可変フォント `fvar`/`gvar`・ボックス折り返し＆禁則＆無限ループ防止・UAX #9 BiDi・縦書き `unicode-vo`・
//!   アンカー原点 `text_layout_metrics`・半透明塗り＋縁取り `Clear`+`Plus` 内部非汚染・`Preview::Scaled` フォント素通し・
//!   1/3/16 スレッド決定性・E9 上界保証・24MP レベル 2 ベンチ）

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::io::Cursor;
use std::time::Instant;

use kura_engine::codec::font::{DEC_ID, FontCodec};
use kura_engine::codec::{CodecSet, Decoder, Tier};
use kura_engine::digest::Hasher;
use kura_engine::doc::{
    DecodeOptions, Expand, FormatChoice, Graph, InputId, InputRole, InputSlot, Node, NodeId,
    OutputId, OutputSpec, PortRef, RULES, SCHEMA,
};
use kura_engine::imaging::color::{
    ColorSpace, ConversionPlan, convert_value, plan_value_conversion,
};
use kura_engine::monitor::{CancelFlag, NoMonitor};
use kura_engine::ops::text::render::{
    FontVariation, TextAlign, TextLayoutMode, TextRenderParams, TextStroke, WritingMode,
    text_layout_metrics,
};
use kura_engine::ops::vector::{GradientStop, StrokeJoin, VectorFill};
use kura_engine::render::Engine;
use kura_engine::render::cache::{FingerprintedInput, NodeCache, RenderOptions};
use kura_engine::render::preview::level_shape;
use kura_engine::shape::{Shape, ValueKind};
use kura_engine::testgen::InputGen;
use kura_engine::testing::font_gen::{
    FontPreset, build_sbix_only_ttf, generate_font_value, preset_bytes, wrap_woff1,
};
use kura_engine::testing::{multi_node_graph, render_multi_with};
use kura_engine::value::{FontData, FontFormat, Raster, Value};
use kura_engine::{EngineError, IssueCode, Limits};
use serde_json::json;

fn render_text(params: &TextRenderParams, presets: &[FontPreset]) -> Value {
    let engine = Engine::new().unwrap();
    let inputs: Vec<Value> = presets
        .iter()
        .map(|&p| generate_font_value(p).unwrap())
        .collect();
    let raw = serde_json::to_value(params).unwrap();
    let g = multi_node_graph("text.render", 1, raw, inputs.len()).unwrap();
    render_multi_with(&engine, &g, &inputs, Default::default(), &NoMonitor).unwrap()
}

fn raster_of(v: &Value) -> &Raster {
    let Value::Image(img) = v else {
        panic!("expected Image, got {:?}", v.kind());
    };
    &img.px
}

fn non_transparent_count(px: &Raster) -> usize {
    px.to_rows()
        .unwrap()
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[3] > 0)
        .count()
}

fn font_data_of(v: &Value) -> &FontData {
    let Value::Font(f) = v else {
        panic!("expected Font");
    };
    f.as_ref()
}

/// E86-1：`Value::Font` / `Shape::Font` / `Limits::max_font_bytes` / ダイジェスト凍結式 / 色空間素通し。
#[test]
fn e86_1_value_font_shape_digest_chunks_and_limits() {
    let v = generate_font_value(FontPreset::Standard).unwrap();
    let fd = font_data_of(&v);
    assert_eq!(v.kind(), ValueKind::Font);
    assert_eq!(
        v.shape(),
        Shape::Font {
            bytes: fd.byte_len(),
            faces: 1,
        }
    );
    assert_eq!(v.shape().value_bytes(), fd.byte_len());
    assert!(v.is_complete());
    assert!(!v.holes_read());

    // 凍結ダイジェスト式：BLAKE3("kura-font-v1" || faces.to_le_bytes() || bytes)
    let mut h = Hasher::new("kura-font-v1");
    h.u32(fd.faces());
    h.raw(fd.bytes());
    assert_eq!(v.digest().unwrap(), h.finish());

    // Limits::max_font_bytes（既定 128 MiB）と 0 拒否・上限超過拒否
    let lim = Limits::default();
    assert_eq!(lim.max_font_bytes, 128 << 20);
    assert!(lim.check(&v.shape()).is_ok());
    assert!(
        lim.check(&Shape::Font { bytes: 0, faces: 1 }).is_err(),
        "0 バイトフォントは拒否"
    );
    assert!(
        lim.check(&Shape::Font {
            bytes: 100,
            faces: 0
        })
        .is_err(),
        "0 face フォントは拒否"
    );
    assert!(
        lim.check(&Shape::Font {
            bytes: (128 << 20) + 1,
            faces: 1
        })
        .is_err(),
        "128 MiB 超過は拒否"
    );
    let tight_val = Limits {
        max_value_bytes: 512,
        ..Limits::default()
    };
    assert!(tight_val.check(&v.shape()).is_err());

    // imaging::color の作業色空間変換境界は警告ゼロの Identity 素通し
    assert!(matches!(
        plan_value_conversion(&v, ColorSpace::DisplayP3, true),
        ConversionPlan::Identity
    ));
    let (out_v, warn) = convert_value(&v, ColorSpace::DisplayP3, true, &NoMonitor).unwrap();
    assert!(
        warn.is_none(),
        "フォントで ColorSpaceAssumed 警告を出さない"
    );
    assert_eq!(out_v, v);
}

/// E86-2：`FontCodec`（`font-kura-dec/1`）の TTF/TTC/WOFF1 決定的デコード・非対応拒否・展開爆弾拒否・中止。
#[test]
fn e86_2_font_codec_ttf_ttc_woff1_deterministic_and_rejects_unsupported() {
    let codecs = CodecSet::pinned();
    let lim = Limits::default();
    let opts = DecodeOptions::default();

    // 能力表：ttf/otf/ttc/woff は font-kura-dec/1（reproducible=true）、woff2 は読めない
    for fmt in ["ttf", "otf", "ttc", "woff"] {
        let cap = codecs.format_caps(fmt).unwrap();
        assert_eq!(cap.decodes_to, &[ValueKind::Font]);
        assert!(cap.readable(), "{fmt} が読める");
        assert_eq!(cap.read[0].codec, DEC_ID);
        assert_eq!(cap.read[0].tier, Tier::Pinned);
        assert!(cap.read[0].reproducible);
    }
    let woff2_cap = codecs.format_caps("woff2").unwrap();
    assert!(woff2_cap.decodes_to.is_empty());
    assert!(!woff2_cap.readable());

    // Standard TTF デコード
    let ttf_bytes = preset_bytes(FontPreset::Standard);
    let (v_ttf, stamp_ttf) = codecs
        .decode(&mut Cursor::new(&ttf_bytes), "ttf", &opts, &lim, &NoMonitor)
        .unwrap();
    assert_eq!(stamp_ttf.codec, DEC_ID);
    assert_eq!(stamp_ttf.tier, Tier::Pinned);
    assert!(stamp_ttf.reproducible);
    assert_eq!(font_data_of(&v_ttf).format(), FontFormat::Ttf);
    assert_eq!(font_data_of(&v_ttf).faces(), 1);

    // WOFF 1.0 決定的 SFNT 展開（Standard TTF と 1 バイト完全一致・複数回一致）
    let woff_bytes = preset_bytes(FontPreset::Woff1);
    let (v_woff1, stamp_w1) = codecs
        .decode(
            &mut Cursor::new(&woff_bytes),
            "woff",
            &opts,
            &lim,
            &NoMonitor,
        )
        .unwrap();
    let (v_woff2, stamp_w2) = codecs
        .decode(
            &mut Cursor::new(&woff_bytes),
            "woff",
            &opts,
            &lim,
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(stamp_w1.value_digest, stamp_w2.value_digest);
    assert_eq!(
        font_data_of(&v_woff1).bytes(),
        font_data_of(&v_woff2).bytes()
    );
    assert_eq!(font_data_of(&v_woff1).format(), FontFormat::Ttf);
    assert_eq!(
        font_data_of(&v_woff1).bytes(),
        font_data_of(&v_ttf).bytes(),
        "WOFF 1.0 展開結果が決定的 SFNT と完全一致"
    );

    // work_bytes / file_work_bytes
    let codec = FontCodec;
    assert_eq!(
        codec.file_work_bytes("ttf", &v_ttf.shape(), ttf_bytes.len() as u64),
        ttf_bytes.len() as u64
    );
    assert_eq!(
        codec.file_work_bytes("woff", &v_woff1.shape(), woff_bytes.len() as u64),
        woff_bytes.len() as u64 + font_data_of(&v_woff1).byte_len()
    );

    // 2 face TTC
    let ttc_bytes = preset_bytes(FontPreset::Ttc2Face);
    let (v_ttc, _) = codecs
        .decode(&mut Cursor::new(&ttc_bytes), "ttc", &opts, &lim, &NoMonitor)
        .unwrap();
    assert_eq!(font_data_of(&v_ttc).format(), FontFormat::Ttc);
    assert_eq!(font_data_of(&v_ttc).faces(), 2);

    // WOFF2 は形式指定・マジック直渡しとも Unsupported
    let fake_woff2 = b"wOF2\x00\x01\x00\x00\x00\x00\x00\x30012345678901234567890123456789012345";
    assert!(matches!(
        codecs.decode(
            &mut Cursor::new(fake_woff2),
            "woff2",
            &opts,
            &lim,
            &NoMonitor
        ),
        Err(EngineError::Unsupported(_))
    ));
    assert!(matches!(
        codec.decode(
            &mut Cursor::new(fake_woff2),
            "woff",
            &opts,
            &lim,
            &NoMonitor
        ),
        Err(EngineError::Unsupported(_))
    ));

    // ビットマップ専用 sbix TTF（および WOFF1 ラップ版）は shape / decode とも Unsupported
    let sbix_ttf = build_sbix_only_ttf();
    assert!(matches!(
        codecs.shape(&mut Cursor::new(&sbix_ttf), "ttf", &opts, &lim),
        Err(EngineError::Unsupported(_))
    ));
    assert!(matches!(
        codecs.decode(&mut Cursor::new(&sbix_ttf), "ttf", &opts, &lim, &NoMonitor),
        Err(EngineError::Unsupported(_))
    ));
    let sbix_woff = wrap_woff1(&sbix_ttf, true);
    assert!(matches!(
        codecs.decode(
            &mut Cursor::new(&sbix_woff),
            "woff",
            &opts,
            &lim,
            &NoMonitor
        ),
        Err(EngineError::Unsupported(_))
    ));

    // max_font_bytes 超過は Limit（展開前拒否）
    let small_lim = Limits {
        max_font_bytes: 512,
        ..Limits::default()
    };
    assert!(matches!(
        codecs.decode(
            &mut Cursor::new(&ttf_bytes),
            "ttf",
            &opts,
            &small_lim,
            &NoMonitor
        ),
        Err(EngineError::Limit(_))
    ));
    assert!(matches!(
        codecs.decode(
            &mut Cursor::new(&woff_bytes),
            "woff",
            &opts,
            &small_lim,
            &NoMonitor
        ),
        Err(EngineError::Limit(_))
    ));

    // WOFF 1.0 不正ヘッダ・テーブル異常拒否
    // 1) numTables = 0
    let mut bad_zero = woff_bytes.clone();
    bad_zero[12..14].copy_from_slice(&0u16.to_be_bytes());
    assert!(matches!(
        codecs.decode(&mut Cursor::new(&bad_zero), "woff", &opts, &lim, &NoMonitor),
        Err(EngineError::Decode { .. })
    ));
    // 2) numTables = 257（> 256）
    let mut bad_many = woff_bytes.clone();
    bad_many[12..14].copy_from_slice(&257u16.to_be_bytes());
    assert!(matches!(
        codecs.decode(&mut Cursor::new(&bad_many), "woff", &opts, &lim, &NoMonitor),
        Err(EngineError::Decode { .. })
    ));
    // 3) 重複タグ（エントリ 1 のタグをエントリ 0 と同一に改竄）
    let mut bad_dup = woff_bytes.clone();
    let tag0 = [bad_dup[44], bad_dup[45], bad_dup[46], bad_dup[47]];
    bad_dup[64..68].copy_from_slice(&tag0);
    assert!(matches!(
        codecs.decode(&mut Cursor::new(&bad_dup), "woff", &opts, &lim, &NoMonitor),
        Err(EngineError::Decode { .. })
    ));
    // 4) totalSfntSize 不一致
    let mut bad_total = woff_bytes.clone();
    let orig_total =
        u32::from_be_bytes([bad_total[16], bad_total[17], bad_total[18], bad_total[19]]);
    bad_total[16..20].copy_from_slice(&(orig_total + 4).to_be_bytes());
    assert!(matches!(
        codecs.decode(
            &mut Cursor::new(&bad_total),
            "woff",
            &opts,
            &lim,
            &NoMonitor
        ),
        Err(EngineError::Decode { .. })
    ));

    // 中止（CancelFlag）
    let flag = CancelFlag::default();
    flag.cancel();
    assert!(matches!(
        codecs.decode(&mut Cursor::new(&woff_bytes), "woff", &opts, &lim, &flag),
        Err(EngineError::Canceled)
    ));
}

/// E86-3：空文字・空白のみ・塗り線なし時の `1×1` 透明 `Tile::Zero` ガードと下線可視性。
#[test]
fn e86_3_text_render_empty_guard_and_zero_ink_cases() {
    let font_val = generate_font_value(FontPreset::Standard).unwrap();
    let fd = font_data_of(&font_val);
    let lim = Limits::default();

    for p in [
        TextRenderParams::default(),
        TextRenderParams {
            text: "   \n  \r\n ".into(),
            ..TextRenderParams::default()
        },
        TextRenderParams {
            text: "ABC".into(),
            fill: VectorFill::None,
            stroke: None,
            ..TextRenderParams::default()
        },
        TextRenderParams {
            text: "ABC".into(),
            fill: VectorFill::Solid {
                color: [255, 255, 255, 0],
            },
            stroke: Some(TextStroke {
                color: [0, 0, 0, 255],
                width: 0.0,
                join: StrokeJoin::Round,
            }),
            ..TextRenderParams::default()
        },
    ] {
        let out = render_text(&p, &[FontPreset::Standard]);
        let px = raster_of(&out);
        assert_eq!((px.width(), px.height()), (1, 1), "text={:?}", p.text);
        assert_eq!(px.to_rows().unwrap(), vec![0, 0, 0, 0]);
        let m = text_layout_metrics(&p, &[fd], &lim).unwrap();
        assert!(m.empty);
        assert_eq!((m.origin_x, m.origin_y, m.width, m.height), (0, 0, 1, 1));
    }

    // 空白のみでも下線オンなら非空の下線が描かれる
    let ul = TextRenderParams {
        text: "   ".into(),
        underline: true,
        ..TextRenderParams::default()
    };
    let out_ul = render_text(&ul, &[FontPreset::Standard]);
    assert!(non_transparent_count(raster_of(&out_ul)) > 0);
}

/// E86-4：合字 `liga`・カーニング `kern`・IVS・補助面・TTC `faceIndex`・フォールバック・可変フォント `wght`。
#[test]
fn e86_4_text_render_shaping_liga_kern_ivs_ttc_fallback_variable() {
    // 1) 合字（`fi`）が別グリフへ置換され幅も縮む
    let fi = render_text(
        &TextRenderParams {
            text: "fi".into(),
            font_size: 48.0,
            ..TextRenderParams::default()
        },
        &[FontPreset::Standard],
    );
    let fi_broken = render_text(
        &TextRenderParams {
            text: "f\u{200C}i".into(),
            font_size: 48.0,
            ..TextRenderParams::default()
        },
        &[FontPreset::Standard],
    );
    assert_ne!(fi.digest().unwrap(), fi_broken.digest().unwrap());
    assert!(
        raster_of(&fi).width() < raster_of(&fi_broken).width(),
        "合字 fi ({}) は非合字 f+ZWNJ+i ({}) より狭い",
        raster_of(&fi).width(),
        raster_of(&fi_broken).width()
    );

    // 2) カーニング（`AV`）が非カーニング対（`AA`）より狭い
    let av = render_text(
        &TextRenderParams {
            text: "AV".into(),
            font_size: 60.0,
            ..TextRenderParams::default()
        },
        &[FontPreset::Standard],
    );
    let aa = render_text(
        &TextRenderParams {
            text: "AA".into(),
            font_size: 60.0,
            ..TextRenderParams::default()
        },
        &[FontPreset::Standard],
    );
    assert!(
        raster_of(&av).width() < raster_of(&aa).width(),
        "GPOS kern: AV ({}) < AA ({})",
        raster_of(&av).width(),
        raster_of(&aa).width()
    );

    // 3) 異体字セレクタ IVS（`辺` vs `辺\u{E0101}`）
    let base_hen = render_text(
        &TextRenderParams {
            text: "辺".into(),
            font_size: 48.0,
            ..TextRenderParams::default()
        },
        &[FontPreset::Standard],
    );
    let ivs_hen = render_text(
        &TextRenderParams {
            text: "辺\u{E0101}".into(),
            font_size: 48.0,
            ..TextRenderParams::default()
        },
        &[FontPreset::Standard],
    );
    assert_ne!(base_hen.digest().unwrap(), ivs_hen.digest().unwrap());

    // 4) 補助面漢字 U+2000B（cmap format 12）
    let ext_b = render_text(
        &TextRenderParams {
            text: "\u{2000B}".into(),
            font_size: 48.0,
            ..TextRenderParams::default()
        },
        &[FontPreset::Standard],
    );
    assert!(non_transparent_count(raster_of(&ext_b)) > 200);

    // 5) TTC faceIndex 0 vs 1（face 1 は太字でインク画素数が増える）
    let f0 = render_text(
        &TextRenderParams {
            text: "Kura".into(),
            face_index: 0,
            font_size: 48.0,
            ..TextRenderParams::default()
        },
        &[FontPreset::Ttc2Face],
    );
    let f1 = render_text(
        &TextRenderParams {
            text: "Kura".into(),
            face_index: 1,
            font_size: 48.0,
            ..TextRenderParams::default()
        },
        &[FontPreset::Ttc2Face],
    );
    assert_ne!(f0.digest().unwrap(), f1.digest().unwrap());
    assert!(non_transparent_count(raster_of(&f1)) > non_transparent_count(raster_of(&f0)));

    // faceIndex 範囲外・fallbackFaceIndices 超過は compile 時に OutOfRange
    let engine = Engine::new().unwrap();
    let ttc = generate_font_value(FontPreset::Ttc2Face).unwrap();
    let bad_face = TextRenderParams {
        text: "A".into(),
        face_index: 2,
        ..TextRenderParams::default()
    };
    let g_bad = multi_node_graph(
        "text.render",
        1,
        serde_json::to_value(&bad_face).unwrap(),
        1,
    )
    .unwrap();
    let issues = engine
        .compile(&g_bad, &BTreeMap::from([(InputId(0), ttc.shape())]))
        .err()
        .unwrap();
    assert_eq!(issues.0[0].code, IssueCode::OutOfRange);

    let bad_fb = TextRenderParams {
        text: "A".into(),
        fallback_face_indices: vec![0],
        ..TextRenderParams::default()
    };
    let g_bad_fb =
        multi_node_graph("text.render", 1, serde_json::to_value(&bad_fb).unwrap(), 1).unwrap();
    let issues_fb = engine
        .compile(&g_bad_fb, &BTreeMap::from([(InputId(0), ttc.shape())]))
        .err()
        .unwrap();
    assert_eq!(issues_fb.0[0].code, IssueCode::OutOfRange);

    // 6) クラスター単位フォールバック（`Aα★`：Standard 単体 vs Standard + FallbackExtra）
    let p_fb = TextRenderParams {
        text: "Aα★".into(),
        font_size: 48.0,
        ..TextRenderParams::default()
    };
    let no_fb = render_text(&p_fb, &[FontPreset::Standard]);
    let with_fb = render_text(&p_fb, &[FontPreset::Standard, FontPreset::FallbackExtra]);
    assert_ne!(no_fb.digest().unwrap(), with_fb.digest().unwrap());

    // 7) 可変フォント `fvar` + `gvar`（wght=400 vs wght=900・未知軸は無視）
    let var_default = render_text(
        &TextRenderParams {
            text: "ABCD".into(),
            font_size: 64.0,
            ..TextRenderParams::default()
        },
        &[FontPreset::Variable],
    );
    let var_unknown_axis = render_text(
        &TextRenderParams {
            text: "ABCD".into(),
            font_size: 64.0,
            variations: vec![FontVariation {
                tag: "opsz".into(),
                value: 24.0,
            }],
            ..TextRenderParams::default()
        },
        &[FontPreset::Variable],
    );
    assert_eq!(
        var_default.digest().unwrap(),
        var_unknown_axis.digest().unwrap(),
        "存在しない可変軸は無視される"
    );
    let var_heavy = render_text(
        &TextRenderParams {
            text: "ABCD".into(),
            font_size: 64.0,
            variations: vec![FontVariation {
                tag: "wght".into(),
                value: 900.0,
            }],
            ..TextRenderParams::default()
        },
        &[FontPreset::Variable],
    );
    assert_ne!(var_default.digest().unwrap(), var_heavy.digest().unwrap());
    assert!(
        non_transparent_count(raster_of(&var_heavy))
            > non_transparent_count(raster_of(&var_default)),
        "wght=900 は wght=400 よりインク画素数が多い"
    );
}

/// E86-5：ボックス折り返し・禁則・極小ボックス無限ループ防止・行別 UAX #9 BiDi。
#[test]
fn e86_5_box_wrapping_kinsoku_infinite_loop_guard_and_bidi() {
    // 1) ボックス折り返しで高さが増え幅が収まる
    let single = render_text(
        &TextRenderParams {
            text: "Hello World Foo Bar Baz".into(),
            font_size: 32.0,
            layout: TextLayoutMode::Point,
            ..TextRenderParams::default()
        },
        &[FontPreset::Standard],
    );
    let wrapped = render_text(
        &TextRenderParams {
            text: "Hello World Foo Bar Baz".into(),
            font_size: 32.0,
            layout: TextLayoutMode::Box,
            box_extent: Some(180.0),
            ..TextRenderParams::default()
        },
        &[FontPreset::Standard],
    );
    assert!(raster_of(&wrapped).height() > raster_of(&single).height() * 2);
    assert!(raster_of(&wrapped).width() < raster_of(&single).width());

    // 2) 極小 boxExtent（boxExtent < fontSize）＋禁則文字連打でも無限ループ・振動ゼロで即終了し E9 を満たす
    let engine = Engine::new().unwrap();
    let font_val = generate_font_value(FontPreset::Standard).unwrap();
    let tiny_box = TextRenderParams {
        text: "。、」』「（ABCDEFGHIJあいうえお".into(),
        font_size: 64.0,
        layout: TextLayoutMode::Box,
        box_extent: Some(1.0),
        ..TextRenderParams::default()
    };
    let g = multi_node_graph(
        "text.render",
        1,
        serde_json::to_value(&tiny_box).unwrap(),
        1,
    )
    .unwrap();
    let plan = engine
        .compile(&g, &BTreeMap::from([(InputId(0), font_val.shape())]))
        .unwrap();
    let out = render_multi_with(&engine, &g, &[font_val], Default::default(), &NoMonitor).unwrap();
    assert!(plan.output_shapes()[0].1.admits(&out.shape()));
    assert!(raster_of(&out).height() > 500);

    // 3) UAX #9 BiDi：RTL 単体・混在・RTL 内複数フォントが正しく描画される
    let rtl_fwd = render_text(
        &TextRenderParams {
            text: "אבגד".into(),
            font_size: 40.0,
            ..TextRenderParams::default()
        },
        &[FontPreset::Standard],
    );
    let rtl_rev = render_text(
        &TextRenderParams {
            text: "דגבא".into(),
            font_size: 40.0,
            ..TextRenderParams::default()
        },
        &[FontPreset::Standard],
    );
    assert_ne!(rtl_fwd.digest().unwrap(), rtl_rev.digest().unwrap());

    let mixed_multi_font = render_text(
        &TextRenderParams {
            text: "Hi אב★גד End".into(),
            font_size: 36.0,
            ..TextRenderParams::default()
        },
        &[FontPreset::Standard, FontPreset::FallbackExtra],
    );
    assert!(non_transparent_count(raster_of(&mixed_multi_font)) > 200);
}

/// E86-6：縦書き（`unicode-vo` 正立＋90° 時計回り回転＋`GSUB(vert/vrt2)`＋多列右→左＋縦ボックス折り返し）。
#[test]
fn e86_6_vertical_writing_unicode_vo_and_vert_substitution() {
    let horiz = render_text(
        &TextRenderParams {
            text: "「あいうー。」".into(),
            font_size: 40.0,
            writing_mode: WritingMode::Horizontal,
            ..TextRenderParams::default()
        },
        &[FontPreset::Standard],
    );
    let vert = render_text(
        &TextRenderParams {
            text: "「あいうー。」".into(),
            font_size: 40.0,
            writing_mode: WritingMode::Vertical,
            ..TextRenderParams::default()
        },
        &[FontPreset::Standard],
    );
    assert!(raster_of(&horiz).width() > raster_of(&horiz).height());
    assert!(raster_of(&vert).height() > raster_of(&vert).width());

    // 縦書き 1 文字 `「` は `vert` 置換により横書きの `「` と画素ダイジェストが異なる
    let h_bracket = render_text(
        &TextRenderParams {
            text: "「".into(),
            font_size: 48.0,
            writing_mode: WritingMode::Horizontal,
            ..TextRenderParams::default()
        },
        &[FontPreset::Standard],
    );
    let v_bracket = render_text(
        &TextRenderParams {
            text: "「".into(),
            font_size: 48.0,
            writing_mode: WritingMode::Vertical,
            ..TextRenderParams::default()
        },
        &[FontPreset::Standard],
    );
    assert_ne!(h_bracket.digest().unwrap(), v_bracket.digest().unwrap());

    // 縦書き混在（正立 `あ` + 90° 回転 `ABC` + 正立 `い`）と多列・縦ボックス折り返し・縦傍線
    let font_val = generate_font_value(FontPreset::Standard).unwrap();
    let fd = font_data_of(&font_val);
    let lim = Limits::default();
    let v_multi = TextRenderParams {
        text: "あABCい\n日本語\n縦書き".into(),
        font_size: 40.0,
        writing_mode: WritingMode::Vertical,
        underline: true,
        strikethrough: true,
        ..TextRenderParams::default()
    };
    let m = text_layout_metrics(&v_multi, &[fd], &lim).unwrap();
    // 1 列目右端 = 0 なので 3 列の左端 origin_x は負側に伸びる
    assert!(m.origin_x < -80, "origin_x={}", m.origin_x);
    let out_multi = render_text(&v_multi, &[FontPreset::Standard]);
    assert_eq!(
        (
            raster_of(&out_multi).width(),
            raster_of(&out_multi).height()
        ),
        (m.width, m.height)
    );

    let v_box = render_text(
        &TextRenderParams {
            text: "あいうえおかきくけこさしすせそ".into(),
            font_size: 32.0,
            writing_mode: WritingMode::Vertical,
            layout: TextLayoutMode::Box,
            box_extent: Some(140.0),
            ..TextRenderParams::default()
        },
        &[FontPreset::Standard],
    );
    assert!(
        raster_of(&v_box).width() > 100,
        "縦ボックス折り返しで複数列に展開される（w={}）",
        raster_of(&v_box).width()
    );
}

/// E86-7：アンカー原点 `(origin_x, origin_y)` の揃え整合と `text_layout_metrics` 一致。
#[test]
fn e86_7_anchor_origin_alignment_and_text_layout_metrics_consistency() {
    let font_val = generate_font_value(FontPreset::Standard).unwrap();
    let fd = font_data_of(&font_val);
    let lim = Limits::default();

    // Point モード：Start (x~0) > Center (x~-w/2) > End (x~-w)
    let mut point_origins = Vec::new();
    for align in [TextAlign::Start, TextAlign::Center, TextAlign::End] {
        let p = TextRenderParams {
            text: "Anchor".into(),
            font_size: 48.0,
            layout: TextLayoutMode::Point,
            align,
            ..TextRenderParams::default()
        };
        let m = text_layout_metrics(&p, &[fd], &lim).unwrap();
        let out = render_text(&p, &[FontPreset::Standard]);
        assert_eq!(
            (raster_of(&out).width(), raster_of(&out).height()),
            (m.width, m.height)
        );
        point_origins.push(m.origin_x);
    }
    assert!(
        point_origins[0] > point_origins[1] && point_origins[1] > point_origins[2],
        "Point 揃え原点: {:?}",
        point_origins
    );

    // Box モード（boxExtent = 500）：Start (~0) < Center (~(500-w)/2) < End (~500-w)
    let mut box_origins = Vec::new();
    for align in [TextAlign::Start, TextAlign::Center, TextAlign::End] {
        let p = TextRenderParams {
            text: "Box".into(),
            font_size: 40.0,
            layout: TextLayoutMode::Box,
            box_extent: Some(500.0),
            align,
            ..TextRenderParams::default()
        };
        let m = text_layout_metrics(&p, &[fd], &lim).unwrap();
        let out = render_text(&p, &[FontPreset::Standard]);
        assert_eq!(
            (raster_of(&out).width(), raster_of(&out).height()),
            (m.width, m.height)
        );
        box_origins.push(m.origin_x);
    }
    assert!(
        box_origins[0] < box_origins[1] && box_origins[1] < box_origins[2],
        "Box 揃え原点: {:?}",
        box_origins
    );
}

/// E86-8：半透明塗り＋縁取りの `Clear`+`Plus` 内部非汚染・塗りなし縁取り・グラデーション退化防御。
#[test]
fn e86_8_fill_stroke_knockout_no_interior_bleed_and_gradients() {
    // 1) 半透明緑塗り [0, 200, 0, 100] + 不透明赤縁取り [255, 0, 0, 255] (width = 10)
    //    グリフ内部に赤が一切透けず、外側に純赤縁取りが存在することを画素検証する
    let semi_stroke = render_text(
        &TextRenderParams {
            text: "A".into(),
            font_size: 160.0,
            fill: VectorFill::Solid {
                color: [0, 200, 0, 100],
            },
            stroke: Some(TextStroke {
                color: [255, 0, 0, 255],
                width: 10.0,
                join: StrokeJoin::Round,
            }),
            ..TextRenderParams::default()
        },
        &[FontPreset::Standard],
    );
    let rows = raster_of(&semi_stroke).to_rows().unwrap();
    let mut pure_interior_green = 0usize;
    let mut pure_exterior_red = 0usize;
    let mut leaked_red_inside = 0usize;
    for px in rows.as_chunks::<4>().0 {
        // 8bit 乗算済み往復（round(200*100/255)=78 -> round(78*255/100)=199）のため ±1 LSB を許容し、R=0/B=0/A=100 を厳密確認
        if px[3] == 100 && px[0] == 0 && (198..=201).contains(&px[1]) && px[2] == 0 {
            pure_interior_green += 1;
        } else if px[3] == 255 && px[0] == 255 && px[1] == 0 && px[2] == 0 {
            pure_exterior_red += 1;
        } else if px[3] == 255 && px[1] > 40 && px[0] > 40 {
            // 半透明緑の下へ不透明赤が透け込んだ混合画素（Clear 抜き漏れ）が広範囲に出ないこと
            leaked_red_inside += 1;
        }
    }
    assert!(
        pure_interior_green > 500,
        "半透明グリフ本体内部の純緑画素が十分あること（{pure_interior_green}）"
    );
    assert!(
        pure_exterior_red > 500,
        "外側の純赤縁取り画素が十分あること（{pure_exterior_red}）"
    );
    assert_eq!(
        leaked_red_inside, 0,
        "半透明塗り内部へ不透明縁取りが透け込まないこと（Clear+Plus）"
    );

    // 2) 塗りなし + 縁取りのみ：中抜き（純縁取り画素あり、塗りなしでも出力される）
    let hollow = render_text(
        &TextRenderParams {
            text: "A".into(),
            font_size: 120.0,
            fill: VectorFill::None,
            stroke: Some(TextStroke {
                color: [20, 80, 240, 255],
                width: 6.0,
                join: StrokeJoin::Miter,
            }),
            ..TextRenderParams::default()
        },
        &[FontPreset::Standard],
    );
    assert!(non_transparent_count(raster_of(&hollow)) > 200);

    // 3) 退化グラデーション（start == end・center == edge）でも NaN/パニックせず描画できる
    for fill in [
        VectorFill::LinearGradient {
            start: [0.5, 0.5],
            end: [0.5, 0.5],
            stops: vec![
                GradientStop {
                    offset: 0.0,
                    color: [255, 0, 0, 255],
                },
                GradientStop {
                    offset: 1.0,
                    color: [0, 0, 255, 255],
                },
            ],
        },
        VectorFill::RadialGradient {
            center: [0.5, 0.5],
            edge: [0.5, 0.5],
            stops: vec![
                GradientStop {
                    offset: 0.0,
                    color: [255, 255, 0, 255],
                },
                GradientStop {
                    offset: 1.0,
                    color: [0, 255, 255, 255],
                },
            ],
        },
    ] {
        let out = render_text(
            &TextRenderParams {
                text: "G".into(),
                font_size: 48.0,
                fill,
                ..TextRenderParams::default()
            },
            &[FontPreset::Standard],
        );
        assert!(non_transparent_count(raster_of(&out)) > 50);
    }
}

/// E86-9：`Preview::Scaled` で `Font` 入力が `Downscale` 継ぎ目なしで素通しされ、レベル 2 合成が通る＆1/3/16T 決定性。
#[test]
fn e86_9_preview_scaled_font_passthrough_and_multithread_determinism() {
    let engine = Engine::new().unwrap();
    let bg = InputGen::Photo {
        w: 512,
        h: 384,
        seed: 2501,
    }
    .generate()
    .unwrap();
    let font = generate_font_value(FontPreset::Standard).unwrap();

    let text_params = TextRenderParams {
        text: "Kura 文字レイヤー\nPreview レベル 2".into(),
        font_size: 64.0,
        stroke: Some(TextStroke {
            color: [0, 0, 0, 255],
            width: 3.0,
            join: StrokeJoin::Round,
        }),
        ..TextRenderParams::default()
    };

    let graph = Graph {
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
                    hash: font.digest().unwrap(),
                },
                decode: DecodeOptions::default(),
            },
        ],
        nodes: vec![
            Node {
                id: NodeId(1),
                op: "text.render".into(),
                v: 1,
                params: serde_json::to_value(&text_params).unwrap(),
                inputs: vec![PortRef::Input { id: InputId(1) }],
                seed: 1,
                enabled: true,
                meta: None,
            },
            Node {
                id: NodeId(2),
                op: "layer.blend".into(),
                v: 2,
                params: json!({
                    "mode": "normal",
                    "opacity": 1.0,
                    "offset": { "x": 24, "y": 24 },
                    "composite": "over"
                }),
                inputs: vec![
                    PortRef::Input { id: InputId(0) },
                    PortRef::Node { id: NodeId(1) },
                ],
                seed: 2,
                enabled: true,
                meta: None,
            },
        ],
        outputs: vec![OutputSpec {
            id: OutputId(0),
            from: PortRef::Node { id: NodeId(2) },
            format: FormatChoice::Keep,
            quantize: None,
            expand: Expand::One,
        }],
        next_id: 3,
        working_color_space: None,
    };

    let shapes = BTreeMap::from([(InputId(0), bg.shape()), (InputId(1), font.shape())]);
    let full_plan = engine.compile(&graph, &shapes).unwrap();
    let lvl_plan = engine.plan_level(&full_plan, 2).unwrap();
    assert_eq!(
        lvl_plan.plan.level(),
        2,
        "Font 入力が full_set へ引きずり込まれずレベル 2 で組めること（fallback={:?}）",
        lvl_plan.fallback
    );
    assert!(lvl_plan.fallback.is_none());
    assert_eq!(
        lvl_plan.plan.output_shapes()[0].1,
        level_shape(&full_plan.output_shapes()[0].1, 2)
    );

    let input_map = BTreeMap::from([
        (
            InputId(0),
            FingerprintedInput::new(bg, Default::default()).unwrap(),
        ),
        (
            InputId(1),
            FingerprintedInput::new(font, Default::default()).unwrap(),
        ),
    ]);

    // 1 / 3 / 16 スレッドでレベル 0・レベル 2 とも 1 ビット完全一致
    for plan in [&full_plan, &lvl_plan.plan] {
        let mut results = Vec::new();
        for threads in [1usize, 3, 16] {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap();
            let rows = pool.install(|| {
                let mut cache = NodeCache::new(64 << 20);
                let out = engine
                    .render_cached(
                        plan,
                        &input_map,
                        &mut cache,
                        &RenderOptions {
                            digests: plan.level() == 0,
                            verify_hits: true,
                            ..RenderOptions::default()
                        },
                        &NoMonitor,
                    )
                    .unwrap();
                raster_of(&out.outputs[0].value).to_rows().unwrap()
            });
            results.push(rows);
        }
        assert!(
            results.windows(2).all(|w| w[0] == w[1]),
            "level={} でスレッド数により結果が変化",
            plan.level()
        );
    }

    // E25：上限超過は compile 時に TooLarge で拒否
    let tiny_lim = Engine::with_limits(Limits {
        max_pixels: 256,
        ..Limits::default()
    })
    .unwrap();
    let huge_text = TextRenderParams {
        text: "あいうえおかきくけこ".into(),
        font_size: 100.0,
        ..TextRenderParams::default()
    };
    let g_huge = multi_node_graph(
        "text.render",
        1,
        serde_json::to_value(&huge_text).unwrap(),
        1,
    )
    .unwrap();
    let font2 = generate_font_value(FontPreset::Standard).unwrap();
    let issues = tiny_lim
        .compile(&g_huge, &BTreeMap::from([(InputId(0), font2.shape())]))
        .err()
        .unwrap();
    assert_eq!(issues.0[0].code, IssueCode::TooLarge);

    // 極太 Miter 縁取り（width = 200.0）が正確外接矩形により偽 Limit を起こさず E9 を満たす
    let thick_miter = TextRenderParams {
        text: "A".into(),
        font_size: 48.0,
        stroke: Some(TextStroke {
            color: [0, 0, 0, 255],
            width: 200.0,
            join: StrokeJoin::Miter,
        }),
        ..TextRenderParams::default()
    };
    let g_miter = multi_node_graph(
        "text.render",
        1,
        serde_json::to_value(&thick_miter).unwrap(),
        1,
    )
    .unwrap();
    let plan_miter = engine
        .compile(&g_miter, &BTreeMap::from([(InputId(0), font2.shape())]))
        .unwrap();
    let out_miter = render_multi_with(
        &engine,
        &g_miter,
        std::slice::from_ref(&font2),
        Default::default(),
        &NoMonitor,
    )
    .unwrap();
    assert!(plan_miter.output_shapes()[0].1.admits(&out_miter.shape()));

    // 極端な負の字間（letterSpacing = -500）でも E9 上界違反を起こさず安全に Limit または上界内に収まる
    let neg_track = TextRenderParams {
        text: "ABCDEFGHIJ".into(),
        font_size: 48.0,
        letter_spacing: -500.0,
        ..TextRenderParams::default()
    };
    let g_neg = multi_node_graph(
        "text.render",
        1,
        serde_json::to_value(&neg_track).unwrap(),
        1,
    )
    .unwrap();
    let plan_neg = engine
        .compile(&g_neg, &BTreeMap::from([(InputId(0), font2.shape())]))
        .unwrap();
    match render_multi_with(&engine, &g_neg, &[font2], Default::default(), &NoMonitor) {
        Ok(out) => assert!(plan_neg.output_shapes()[0].1.admits(&out.shape())),
        Err(EngineError::Limit(_)) => {}
        Err(EngineError::AtNode { source, .. }) if matches!(*source, EngineError::Limit(_)) => {}
        Err(e) => panic!("予期しないエラー: {e:?}"),
    }
}

/// E86-10（`#[ignore]`）：24MP（6000×4000）背景＋40 字日英混在文字レイヤーのレベル 2（1500×1000）
/// 編集プレビュー 1 操作を 3 スレッド（`--release`）で計測し、p95 ≤ 25 ms を確認する。
#[test]
#[ignore]
#[allow(clippy::disallowed_methods)]
fn e86_10_bench_24mp_text_preview_stage2() {
    let engine = Engine::new().unwrap();
    let bg = InputGen::Photo {
        w: 6000,
        h: 4000,
        seed: 2510,
    }
    .generate()
    .unwrap();
    let font = generate_font_value(FontPreset::Standard).unwrap();
    let font_hash = font.digest().unwrap();

    let make_graph = |i: usize| -> Graph {
        let p = TextRenderParams {
            text: format!(
                "Kura M25 文字レイヤー試作 {i:02}：日本語とEnglish混在40文字の見本です。"
            ),
            font_size: 72.0,
            layout: TextLayoutMode::Box,
            box_extent: Some(1400.0),
            fill: VectorFill::LinearGradient {
                start: [0.0, 0.0],
                end: [1.0, 1.0],
                stops: vec![
                    GradientStop {
                        offset: 0.0,
                        color: [255, 255, 255, 255],
                    },
                    GradientStop {
                        offset: 1.0,
                        color: [120, 210, 255, 255],
                    },
                ],
            },
            stroke: Some(TextStroke {
                color: [16, 20, 32, 255],
                width: 4.0,
                join: StrokeJoin::Round,
            }),
            ..TextRenderParams::default()
        };
        Graph {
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
                    role: InputRole::Fixed { hash: font_hash },
                    decode: DecodeOptions::default(),
                },
            ],
            nodes: vec![
                Node {
                    id: NodeId(1),
                    op: "text.render".into(),
                    v: 1,
                    params: serde_json::to_value(&p).unwrap(),
                    inputs: vec![PortRef::Input { id: InputId(1) }],
                    seed: 1,
                    enabled: true,
                    meta: None,
                },
                Node {
                    id: NodeId(2),
                    op: "layer.blend".into(),
                    v: 2,
                    params: json!({
                        "mode": "normal",
                        "opacity": 1.0,
                        "offset": { "x": 120, "y": 160 },
                        "composite": "over"
                    }),
                    inputs: vec![
                        PortRef::Input { id: InputId(0) },
                        PortRef::Node { id: NodeId(1) },
                    ],
                    seed: 2,
                    enabled: true,
                    meta: None,
                },
            ],
            outputs: vec![OutputSpec {
                id: OutputId(0),
                from: PortRef::Node { id: NodeId(2) },
                format: FormatChoice::Keep,
                quantize: None,
                expand: Expand::One,
            }],
            next_id: 3,
            working_color_space: None,
        }
    };

    let shapes = BTreeMap::from([(InputId(0), bg.shape()), (InputId(1), font.shape())]);
    let input_map = BTreeMap::from([
        (
            InputId(0),
            FingerprintedInput::new(bg, Default::default()).unwrap(),
        ),
        (
            InputId(1),
            FingerprintedInput::new(font, Default::default()).unwrap(),
        ),
    ]);

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(3)
        .build()
        .unwrap();

    pool.install(|| {
        let mut cache = NodeCache::new(512 << 20);
        // ウォームアップ（背景のレベル 2 Downscale をキャッシュへ乗せる）
        let g0 = make_graph(0);
        let p0 = engine.compile(&g0, &shapes).unwrap();
        let l0 = engine.plan_level(&p0, 2).unwrap();
        assert_eq!(l0.plan.level(), 2);
        let _ = engine
            .render_cached(&l0.plan, &input_map, &mut cache, &RenderOptions::default(), &NoMonitor)
            .unwrap();

        let mut samples_ms = Vec::with_capacity(20);
        for i in 1..=20 {
            let gi = make_graph(i);
            let t0 = Instant::now();
            let pi = engine.compile(&gi, &shapes).unwrap();
            let li = engine.plan_level(&pi, 2).unwrap();
            assert_eq!(li.plan.level(), 2);
            let _ = engine
                .render_cached(
                    &li.plan,
                    &input_map,
                    &mut cache,
                    &RenderOptions::default(),
                    &NoMonitor,
                )
                .unwrap();
            samples_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        samples_ms.sort_by(|a, b| a.total_cmp(b));
        let p50 = samples_ms[samples_ms.len() / 2];
        let p95 = samples_ms[(samples_ms.len() * 95).div_ceil(100) - 1];
        eprintln!(
            "[M25 Stage 1 24MP level-2 text preview, 3T] p50={p50:.2} ms, p95={p95:.2} ms, max={:.2} ms",
            samples_ms[samples_ms.len() - 1]
        );
        assert!(p95 <= 25.0, "24MP レベル 2 文字プレビュー p95={p95:.2} ms > 25 ms");
    });
}

/// E86-11（回帰 C1 + m2）：`FontCodec` の悪意ある SFNT/TTC DoS 防御（`num_tables > 512`・`num_fonts > 1024`
/// 即時拒否・重複オフセット 1024 face TTC の O(1) 重複排除）および巨大トレーラ WOFF 1.0 のヘッダ段階 `Limit` 拒否。
#[test]
fn e86_11_font_codec_dos_guards_and_woff_limit() {
    let codecs = CodecSet::pinned();
    let lim = Limits::default();
    let opts = DecodeOptions::default();

    // 1) SFNT num_tables = 513（> 512）はファイル長が十分あっても即 Decode 拒否
    let mut many_tables = preset_bytes(FontPreset::Standard);
    many_tables[4..6].copy_from_slice(&513u16.to_be_bytes());
    let min_dir_len = 12 + 513 * 16;
    if many_tables.len() < min_dir_len {
        many_tables.resize(min_dir_len, 0);
    }
    assert!(matches!(
        codecs.shape(&mut Cursor::new(&many_tables), "ttf", &opts, &lim),
        Err(EngineError::Decode { .. })
    ));
    assert!(matches!(
        codecs.decode(
            &mut Cursor::new(&many_tables),
            "ttf",
            &opts,
            &lim,
            &NoMonitor
        ),
        Err(EngineError::Decode { .. })
    ));

    // 2) TTC num_fonts = 1025（> 1024）は即 Decode 拒否
    let std_ttf = preset_bytes(FontPreset::Standard);
    let build_dup_ttc = |faces: u32| -> Vec<u8> {
        let sfnt_off = 12u32 + faces * 4;
        let mut ttc = Vec::with_capacity(sfnt_off as usize + std_ttf.len());
        ttc.extend_from_slice(b"ttcf");
        ttc.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        ttc.extend_from_slice(&faces.to_be_bytes());
        for _ in 0..faces {
            ttc.extend_from_slice(&sfnt_off.to_be_bytes());
        }
        ttc.extend_from_slice(&std_ttf);
        ttc
    };
    let too_many_faces = build_dup_ttc(1_025);
    assert!(matches!(
        codecs.shape(&mut Cursor::new(&too_many_faces), "ttc", &opts, &lim),
        Err(EngineError::Decode { .. })
    ));
    assert!(matches!(
        codecs.decode(
            &mut Cursor::new(&too_many_faces),
            "ttc",
            &opts,
            &lim,
            &NoMonitor
        ),
        Err(EngineError::Decode { .. })
    ));

    // 3) 重複オフセット 1024 face TTC は O(1) 重複排除で高速に shape / decode 成功する
    let dup_1024 = build_dup_ttc(1_024);
    let (shape_1024, _) = codecs
        .shape(&mut Cursor::new(&dup_1024), "ttc", &opts, &lim)
        .unwrap();
    assert_eq!(
        shape_1024,
        Shape::Font {
            bytes: dup_1024.len() as u64,
            faces: 1_024,
        }
    );
    let (val_1024, _) = codecs
        .decode(&mut Cursor::new(&dup_1024), "ttc", &opts, &lim, &NoMonitor)
        .unwrap();
    assert_eq!(font_data_of(&val_1024).faces(), 1_024);
    assert_eq!(font_data_of(&val_1024).format(), FontFormat::Ttc);

    // 4) 巨大未参照トレーラを持つ WOFF 1.0（totalSfntSize は上限内だが file_len が上限超）はヘッダ段階で即 Limit
    let mut bloated_woff = preset_bytes(FontPreset::Woff1);
    let total_sfnt = u32::from_be_bytes([
        bloated_woff[16],
        bloated_woff[17],
        bloated_woff[18],
        bloated_woff[19],
    ]);
    let trailer_lim = Limits {
        max_font_bytes: u64::from(total_sfnt) + 64,
        ..Limits::default()
    };
    bloated_woff.resize(trailer_lim.max_font_bytes as usize + 512, 0);
    let new_len = bloated_woff.len() as u32;
    bloated_woff[8..12].copy_from_slice(&new_len.to_be_bytes());
    assert!(matches!(
        codecs.shape(&mut Cursor::new(&bloated_woff), "woff", &opts, &trailer_lim),
        Err(EngineError::Limit(_))
    ));
    assert!(matches!(
        codecs.decode(
            &mut Cursor::new(&bloated_woff),
            "woff",
            &opts,
            &trailer_lim,
            &NoMonitor
        ),
        Err(EngineError::Limit(_))
    ));
}

/// E86-12（回帰 M2）：負の `letterSpacing`（`-100`・`-500`）での `Point` 描画および `Box` 折り返しの
/// 正常動作と E9 上界適合（`Limit` 誤拒否・負幅発散の防止）。
#[test]
fn e86_12_negative_letter_spacing_point_and_box_wrap() {
    let engine = Engine::new().unwrap();
    let font = generate_font_value(FontPreset::Standard).unwrap();

    // 1) Point モード: fontSize=12, letterSpacing=-100 で左方向へ広がる 5 文字が Limit にならず E9 適合
    let p_point = TextRenderParams {
        text: "ABCDE".into(),
        font_size: 12.0,
        letter_spacing: -100.0,
        ..TextRenderParams::default()
    };
    let g_point =
        multi_node_graph("text.render", 1, serde_json::to_value(&p_point).unwrap(), 1).unwrap();
    let plan_point = engine
        .compile(&g_point, &BTreeMap::from([(InputId(0), font.shape())]))
        .unwrap();
    let out_point = render_multi_with(
        &engine,
        &g_point,
        std::slice::from_ref(&font),
        Default::default(),
        &NoMonitor,
    )
    .unwrap();
    assert!(plan_point.output_shapes()[0].1.admits(&out_point.shape()));
    let r_point = raster_of(&out_point);
    assert!(
        r_point.width() > 300,
        "Point 負字間で左へ十分広がること: w={}",
        r_point.width()
    );
    assert!(non_transparent_count(r_point) > 0);

    // 2) Box モード: boxExtent=50, letterSpacing=-100 で負幅発散せず実スパン超過により複数行へ折り返す
    let p_box = TextRenderParams {
        text: "ABCDE".into(),
        font_size: 12.0,
        layout: TextLayoutMode::Box,
        box_extent: Some(50.0),
        letter_spacing: -100.0,
        ..TextRenderParams::default()
    };
    let g_box =
        multi_node_graph("text.render", 1, serde_json::to_value(&p_box).unwrap(), 1).unwrap();
    let plan_box = engine
        .compile(&g_box, &BTreeMap::from([(InputId(0), font.shape())]))
        .unwrap();
    let out_box = render_multi_with(
        &engine,
        &g_box,
        std::slice::from_ref(&font),
        Default::default(),
        &NoMonitor,
    )
    .unwrap();
    assert!(plan_box.output_shapes()[0].1.admits(&out_box.shape()));
    let r_box = raster_of(&out_box);
    assert!(
        r_box.width() < 80 && r_box.height() > r_point.height() * 3,
        "Box 負字間は 5 行へ折り返し幅が収まること: box={}×{}, point={}×{}",
        r_box.width(),
        r_box.height(),
        r_point.width(),
        r_point.height()
    );

    // 3) 極端な負の字間（-500）でも Point / 縦書き Box とも E9 上界内で正常描画する
    let p_extreme = TextRenderParams {
        text: "ABCDEFGHIJ".into(),
        font_size: 48.0,
        letter_spacing: -500.0,
        ..TextRenderParams::default()
    };
    let g_ext = multi_node_graph(
        "text.render",
        1,
        serde_json::to_value(&p_extreme).unwrap(),
        1,
    )
    .unwrap();
    let plan_ext = engine
        .compile(&g_ext, &BTreeMap::from([(InputId(0), font.shape())]))
        .unwrap();
    let out_ext = render_multi_with(
        &engine,
        &g_ext,
        std::slice::from_ref(&font),
        Default::default(),
        &NoMonitor,
    )
    .unwrap();
    assert!(plan_ext.output_shapes()[0].1.admits(&out_ext.shape()));

    let p_vbox = TextRenderParams {
        text: "ABCDE".into(),
        font_size: 16.0,
        writing_mode: WritingMode::Vertical,
        layout: TextLayoutMode::Box,
        box_extent: Some(60.0),
        letter_spacing: -100.0,
        ..TextRenderParams::default()
    };
    let g_vbox =
        multi_node_graph("text.render", 1, serde_json::to_value(&p_vbox).unwrap(), 1).unwrap();
    let plan_vbox = engine
        .compile(&g_vbox, &BTreeMap::from([(InputId(0), font.shape())]))
        .unwrap();
    let out_vbox =
        render_multi_with(&engine, &g_vbox, &[font], Default::default(), &NoMonitor).unwrap();
    assert!(plan_vbox.output_shapes()[0].1.admits(&out_vbox.shape()));
}

/// E86-13（回帰 M1 + M3 + m1）：縦書き 90° 回転ランでの `g.y_offset` 符号方向（`+y_offset` → 画面右 `+X`）、
/// BiDi ラン境界での複スカラークラスタ非脱落、および `infer` 非フォント入力時の明示 `BadInput` 返却。
#[test]
fn e86_13_vertical_rotated_y_offset_direction_bidi_cluster_and_infer_error() {
    let engine = Engine::new().unwrap();

    // 1) 縦書き 90° 回転ランの y_offset 方向検証：
    //    Standard TTF の GPOS PairPos ("A","V") を X_ADVANCE(-180) から Y_PLACEMENT(+300) へ差し替え、
    //    縦書き "AV" で上半分にある 'A' のインク重心 X が下半分 'V' に対して +X（右）へ移動することを確認
    let mut patched_ttf = preset_bytes(FontPreset::Standard);
    let num_tables = u16::from_be_bytes([patched_ttf[4], patched_ttf[5]]) as usize;
    let mut gpos_off = None;
    for i in 0..num_tables {
        let rec = 12 + i * 16;
        if &patched_ttf[rec..rec + 4] == b"GPOS" {
            gpos_off = Some(u32::from_be_bytes([
                patched_ttf[rec + 8],
                patched_ttf[rec + 9],
                patched_ttf[rec + 10],
                patched_ttf[rec + 11],
            ]) as usize);
            break;
        }
    }
    let gpos_off = gpos_off.expect("Standard TTF に GPOS があること");
    let lookup_list_off =
        u16::from_be_bytes([patched_ttf[gpos_off + 8], patched_ttf[gpos_off + 9]]) as usize;
    let lk0_rel = u16::from_be_bytes([
        patched_ttf[gpos_off + lookup_list_off + 2],
        patched_ttf[gpos_off + lookup_list_off + 3],
    ]) as usize;
    let lk0_off = gpos_off + lookup_list_off + lk0_rel;
    let sub_rel = u16::from_be_bytes([patched_ttf[lk0_off + 6], patched_ttf[lk0_off + 7]]) as usize;
    let sub_off = lk0_off + sub_rel;
    assert_eq!(
        u16::from_be_bytes([patched_ttf[sub_off + 4], patched_ttf[sub_off + 5]]),
        0x0004,
        "元の valueFormat1 は X_ADVANCE"
    );
    assert_eq!(
        i16::from_be_bytes([patched_ttf[sub_off + 22], patched_ttf[sub_off + 23]]),
        -120,
        "元の value1 は -120"
    );
    // valueFormat1 = 0x0002 (Y_PLACEMENT), value1 = +300（Y-up +300 -> 90° CW 回転後は画面右 +X）
    patched_ttf[sub_off + 4..sub_off + 6].copy_from_slice(&0x0002u16.to_be_bytes());
    patched_ttf[sub_off + 22..sub_off + 24].copy_from_slice(&300i16.to_be_bytes());

    let codecs = CodecSet::pinned();
    let (v_yoff_font, _) = codecs
        .decode(
            &mut Cursor::new(&patched_ttf),
            "ttf",
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    let v_base_font = generate_font_value(FontPreset::Standard).unwrap();

    let v_params = TextRenderParams {
        text: "AV".into(),
        font_size: 100.0,
        writing_mode: WritingMode::Vertical,
        ..TextRenderParams::default()
    };
    let g_av = multi_node_graph(
        "text.render",
        1,
        serde_json::to_value(&v_params).unwrap(),
        1,
    )
    .unwrap();
    let out_base = render_multi_with(
        &engine,
        &g_av,
        std::slice::from_ref(&v_base_font),
        Default::default(),
        &NoMonitor,
    )
    .unwrap();
    let out_yoff = render_multi_with(
        &engine,
        &g_av,
        &[v_yoff_font],
        Default::default(),
        &NoMonitor,
    )
    .unwrap();

    // 上半分（'A'）と下半分（'V'）それぞれのインク重心 X の差を比較する
    let half_mean_x_diff = |r: &Raster| -> f64 {
        let w = r.width() as usize;
        let h = r.height() as usize;
        let mid_y = h / 2;
        let rows = r.to_rows().unwrap();
        let (mut sum_top, mut cnt_top) = (0.0f64, 0.0f64);
        let (mut sum_bot, mut cnt_bot) = (0.0f64, 0.0f64);
        for y in 0..h {
            let row = &rows[y * w * 4..(y + 1) * w * 4];
            for (x, px) in row.as_chunks::<4>().0.iter().enumerate() {
                if px[3] > 0 {
                    let wt = f64::from(px[3]);
                    if y < mid_y {
                        sum_top += x as f64 * wt;
                        cnt_top += wt;
                    } else {
                        sum_bot += x as f64 * wt;
                        cnt_bot += wt;
                    }
                }
            }
        }
        (sum_top / cnt_top) - (sum_bot / cnt_bot)
    };
    let base_diff = half_mean_x_diff(raster_of(&out_base));
    let yoff_diff = half_mean_x_diff(raster_of(&out_yoff));
    assert!(
        yoff_diff - base_diff > 20.0,
        "縦書き 90° 回転の +y_offset は +X（右）方向へ動くこと: base_diff={base_diff:.2}, yoff_diff={yoff_diff:.2}"
    );

    // 2) BiDi ラン境界の複スカラークラスタ（基底＋IVS）が脱落しないこと（M3）
    let out_without_ivs = render_text(
        &TextRenderParams {
            text: "\u{05D0}A".into(),
            font_size: 48.0,
            ..TextRenderParams::default()
        },
        &[FontPreset::Standard],
    );
    let out_with_ivs = render_text(
        &TextRenderParams {
            text: "\u{05D0}漢\u{E0100}A".into(),
            font_size: 48.0,
            ..TextRenderParams::default()
        },
        &[FontPreset::Standard],
    );
    assert!(
        raster_of(&out_with_ivs).width() > raster_of(&out_without_ivs).width()
            && non_transparent_count(raster_of(&out_with_ivs))
                > non_transparent_count(raster_of(&out_without_ivs)),
        "BiDi 遷移上の複スカラークラスタが脱落せず描画されること"
    );

    // 3) 非フォント主入力で infer が空 Issues ではなく明示 BadInput を返すこと（m1）
    let g_img = multi_node_graph(
        "text.render",
        1,
        serde_json::to_value(TextRenderParams::default()).unwrap(),
        1,
    )
    .unwrap();
    let img_shape = Shape::Image {
        w: kura_engine::Dim::Exact(16),
        h: kura_engine::Dim::Exact(16),
        fmt: kura_engine::value::PixelFormat::Rgba8,
    };
    let issues = engine
        .compile(&g_img, &BTreeMap::from([(InputId(0), img_shape)]))
        .err()
        .expect("画像入力は拒否されること");
    assert!(!issues.is_empty());
    assert!(issues.0.iter().any(|i| i.code == IssueCode::BadInput));
}
