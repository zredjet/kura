//! M25 段 7 受け入れテスト E90（docs/editing.md §17 E90・§25.7・docs/roadmap.md M25 完了条件）：
//!
//! 同一文書（横書き／縦書き日英混在＋可変フォント軸＋主／補助フォントフォールバック＋TTC 別 face＋
//! 図形＋4 種同時 `layer.effects`）と固定素材フォントから、OS システムフォント列挙を一切呼ばず、
//! 独立した別エンジン間・1 / 3 / 16 スレッド間・TTF 由来と WOFF 1.0 由来の同一 SFNT フォント間・
//! canonical JSON 往復間で **1 ビット（PNG 1 バイト）完全一致** することを検証する。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::io::Cursor;

use kura_engine::codec::CodecSet;
use kura_engine::doc::{
    DecodeOptions, Graph, InputId, InputRole, InputSlot, LayerRole, Node, NodeId, NodeMeta, PortRef,
};
use kura_engine::ops::layer::effects::{
    DropShadowEffect, InnerGlowEffect, LayerEffectsParams, OuterGlowEffect, StrokeEffect,
    StrokePosition, effects_pad,
};
use kura_engine::ops::shape::render::{
    ShapeKind, ShapeRenderParams, StrokeAlign, StrokeCap, VectorStroke, shape_to_vector_path,
};
use kura_engine::ops::text::render::{
    FontVariation, TextAlign, TextLayoutMode, TextRenderParams, TextStroke, WritingMode,
};
use kura_engine::ops::vector::{GradientStop, StrokeJoin, VectorFill};
use kura_engine::render::{Engine, InputValue};
use kura_engine::testgen::InputGen;
use kura_engine::testing::font_gen::{FontPreset, preset_bytes, preset_format};
use kura_engine::{Digest, Limits, NoMonitor, Value};
use serde_json::{Value as J, json};

fn push_node(
    g: &mut Graph,
    op: &str,
    v: u16,
    params: J,
    inputs: Vec<PortRef>,
    seed: u64,
    role: Option<LayerRole>,
) -> NodeId {
    let id = NodeId(g.next_id);
    g.next_id += 1;
    g.nodes.push(Node {
        id,
        op: op.into(),
        v,
        params,
        inputs,
        seed,
        enabled: true,
        meta: role.map(|r| NodeMeta {
            name: None,
            locked: false,
            role: Some(r),
        }),
    });
    id
}

fn decode_preset(codecs: &CodecSet, preset: FontPreset) -> Value {
    let bytes = preset_bytes(preset);
    let fmt = preset_format(preset);
    let (v, _) = codecs
        .decode(
            &mut Cursor::new(bytes),
            fmt,
            &DecodeOptions::default(),
            &Limits::default(),
            &NoMonitor,
        )
        .unwrap();
    v
}

/// 横書き（可変フォント軸＋補助フォールバック）＋縦書き（`vrt2`/`vert`）＋TTC face 1＋図形＋4 種効果の複合文書。
fn build_e90_determinism_graph(
    var_hash: Digest,
    fb_hash: Digest,
    std_hash: Digest,
    ttc_hash: Digest,
    use_vector_path_shape: bool,
) -> Graph {
    let mut g = Graph::new_single();
    for (idx, hash) in [var_hash, fb_hash, std_hash, ttc_hash]
        .into_iter()
        .enumerate()
    {
        g.inputs.push(InputSlot {
            id: InputId((idx + 1) as u16),
            role: InputRole::Fixed { hash },
            decode: Default::default(),
        });
    }

    // 1. 図形（星形：プリミティブ vs shape_to_vector_path 変換後を切替検証可能）＋4 効果同時
    let star_kind = ShapeKind::Star {
        width: 140.0,
        height: 140.0,
        points: 5,
        inner_ratio: 0.44,
        rotation_deg: 18.0,
    };
    let shape_kind = if use_vector_path_shape {
        ShapeKind::Path {
            path: shape_to_vector_path(&star_kind),
        }
    } else {
        star_kind
    };
    let shape_p = ShapeRenderParams {
        shape: shape_kind,
        fill: VectorFill::RadialGradient {
            center: [0.4, 0.4],
            edge: [1.0, 0.5],
            stops: vec![
                GradientStop {
                    offset: 0.0,
                    color: [255, 224, 96, 240],
                },
                GradientStop {
                    offset: 1.0,
                    color: [220, 88, 64, 240],
                },
            ],
        },
        stroke: Some(VectorStroke {
            color: [24, 30, 48, 255],
            width: 4.0,
            align: StrokeAlign::Outside,
            cap: StrokeCap::Round,
            join: StrokeJoin::Round,
            miter_limit: 4.0,
            dash: Vec::new(),
            dash_offset: 0.0,
        }),
        scale_level: 0,
    };
    let shape_node = push_node(
        &mut g,
        "shape.render",
        1,
        serde_json::to_value(&shape_p).unwrap(),
        vec![],
        10,
        Some(LayerRole::Shape),
    );
    let fx_p = LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Outside,
            width: 3,
            color: [250, 248, 240, 255],
            opacity: 92,
        }),
        drop_shadow: Some(DropShadowEffect {
            enabled: true,
            offset_x: 6,
            offset_y: 8,
            blur: 8,
            spread: 2,
            color: [10, 12, 20, 255],
            opacity: 80,
        }),
        outer_glow: Some(OuterGlowEffect {
            enabled: true,
            blur: 6,
            spread: 1,
            color: [80, 200, 255, 255],
            opacity: 70,
        }),
        inner_glow: Some(InnerGlowEffect {
            enabled: true,
            blur: 4,
            choke: 1,
            color: [255, 240, 160, 255],
            opacity: 65,
        }),
        preview_pad: None,
    };
    let [fxl, fxt, _, _] = effects_pad(&fx_p);
    let shape_fx = push_node(
        &mut g,
        "layer.effects",
        1,
        serde_json::to_value(&fx_p).unwrap(),
        vec![PortRef::Node { id: shape_node }],
        11,
        None,
    );
    let b1 = push_node(
        &mut g,
        "layer.blend",
        2,
        json!({
            "mode": "normal",
            "opacity": 1.0,
            "offset": { "x": 180 - i64::from(fxl), "y": 140 - i64::from(fxt) },
            "composite": "over"
        }),
        vec![
            PortRef::Input { id: InputId(0) },
            PortRef::Node { id: shape_fx },
        ],
        12,
        None,
    );

    // 2. 横書き日英混在＋可変フォント軸（wght=780）＋補助フォールバック（αβγ★♠）＋効果
    let horiz_p = TextRenderParams {
        text: "日本語組版 Kura 2026 ★αβγ♠\n可変軸と図形表現の見本！".into(),
        face_index: 0,
        fallback_face_indices: vec![0],
        font_size: 28.0,
        writing_mode: WritingMode::Horizontal,
        layout: TextLayoutMode::Box,
        box_extent: Some(260.0),
        align: TextAlign::Start,
        line_height: 1.35,
        letter_spacing: 1.5,
        underline: true,
        strikethrough: false,
        variations: vec![FontVariation {
            tag: "wght".into(),
            value: 780.0,
        }],
        fill: VectorFill::LinearGradient {
            start: [0.0, 0.0],
            end: [1.0, 1.0],
            stops: vec![
                GradientStop {
                    offset: 0.0,
                    color: [255, 245, 210, 255],
                },
                GradientStop {
                    offset: 1.0,
                    color: [120, 215, 255, 255],
                },
            ],
        },
        stroke: Some(TextStroke {
            color: [18, 22, 34, 255],
            width: 2.0,
            join: StrokeJoin::Round,
        }),
        scale_level: 0,
    };
    let horiz_node = push_node(
        &mut g,
        "text.render",
        1,
        serde_json::to_value(&horiz_p).unwrap(),
        vec![
            PortRef::Input { id: InputId(1) },
            PortRef::Input { id: InputId(2) },
        ],
        20,
        Some(LayerRole::Text),
    );
    let horiz_fx = push_node(
        &mut g,
        "layer.effects",
        1,
        serde_json::to_value(&fx_p).unwrap(),
        vec![PortRef::Node { id: horiz_node }],
        21,
        None,
    );
    let b2 = push_node(
        &mut g,
        "layer.blend",
        2,
        json!({
            "mode": "normal",
            "opacity": 1.0,
            "offset": { "x": 20 - i64::from(fxl), "y": 24 - i64::from(fxt) },
            "composite": "over"
        }),
        vec![PortRef::Node { id: b1 }, PortRef::Node { id: horiz_fx }],
        22,
        None,
    );

    // 3. 縦書き日英混在（Standard TTF / WOFF1 差し替え検証対象）
    let vert_p = TextRenderParams {
        text: "「縦書き・組版（2026）」\n日本語ーKura!".into(),
        face_index: 0,
        fallback_face_indices: Vec::new(),
        font_size: 26.0,
        writing_mode: WritingMode::Vertical,
        layout: TextLayoutMode::Box,
        box_extent: Some(240.0),
        align: TextAlign::Start,
        line_height: 1.35,
        letter_spacing: 0.5,
        underline: false,
        strikethrough: true,
        variations: Vec::new(),
        fill: VectorFill::Solid {
            color: [255, 168, 120, 255],
        },
        stroke: Some(TextStroke {
            color: [20, 16, 28, 255],
            width: 1.5,
            join: StrokeJoin::Bevel,
        }),
        scale_level: 0,
    };
    let vert_node = push_node(
        &mut g,
        "text.render",
        1,
        serde_json::to_value(&vert_p).unwrap(),
        vec![PortRef::Input { id: InputId(3) }],
        30,
        Some(LayerRole::Text),
    );
    let b3 = push_node(
        &mut g,
        "layer.blend",
        2,
        json!({
            "mode": "normal",
            "opacity": 0.95,
            "offset": { "x": 300, "y": 24 },
            "composite": "over"
        }),
        vec![PortRef::Node { id: b2 }, PortRef::Node { id: vert_node }],
        31,
        None,
    );

    // 4. TTC faceIndex = 1（太字 face）
    let ttc_p = TextRenderParams {
        text: "TTC Bold 見本 2026".into(),
        face_index: 1,
        fallback_face_indices: Vec::new(),
        font_size: 24.0,
        writing_mode: WritingMode::Horizontal,
        layout: TextLayoutMode::Point,
        box_extent: None,
        align: TextAlign::Start,
        line_height: 1.3,
        letter_spacing: 0.0,
        underline: false,
        strikethrough: false,
        variations: Vec::new(),
        fill: VectorFill::Solid {
            color: [240, 255, 220, 255],
        },
        stroke: None,
        scale_level: 0,
    };
    let ttc_node = push_node(
        &mut g,
        "text.render",
        1,
        serde_json::to_value(&ttc_p).unwrap(),
        vec![PortRef::Input { id: InputId(4) }],
        40,
        Some(LayerRole::Text),
    );
    let b4 = push_node(
        &mut g,
        "layer.blend",
        2,
        json!({
            "mode": "normal",
            "opacity": 1.0,
            "offset": { "x": 28, "y": 280 },
            "composite": "over"
        }),
        vec![PortRef::Node { id: b3 }, PortRef::Node { id: ttc_node }],
        41,
        None,
    );
    g.outputs[0].from = PortRef::Node { id: b4 };
    g
}

/// E90-1：同一文書＋固定素材フォントから、独立エンジン間・1/3/16 スレッド間・TTF ⇔ WOFF 1.0 同一 SFNT 間・
/// canonical JSON 往復間・`shape_to_vector_path` 変換前後で OS フォント DB 非参照のまま 1 ビット（PNG 1 バイト）完全一致する。
#[test]
fn e90_os_font_independent_1bit_determinism() {
    let codecs = CodecSet::pinned();
    let bg = InputGen::Photo {
        w: 384,
        h: 320,
        seed: 2590,
    }
    .generate()
    .unwrap();
    let font_var = decode_preset(&codecs, FontPreset::Variable);
    let font_fb = decode_preset(&codecs, FontPreset::FallbackExtra);
    let font_std_ttf = decode_preset(&codecs, FontPreset::Standard);
    let font_std_woff1 = decode_preset(&codecs, FontPreset::Woff1);
    let font_ttc = decode_preset(&codecs, FontPreset::Ttc2Face);

    // 同一 SFNT の TTF と WOFF 1.0 展開後 Value::Font は 1 ビット完全一致する
    let std_digest = font_std_ttf.digest().unwrap();
    assert_eq!(
        std_digest,
        font_std_woff1.digest().unwrap(),
        "TTF と WOFF 1.0 展開後の FontData ダイジェストが一致していません"
    );

    let bg_hash = Digest([0x90; 32]);
    let var_hash = font_var.digest().unwrap();
    let fb_hash = font_fb.digest().unwrap();
    let ttc_hash = font_ttc.digest().unwrap();

    let graph_prim = build_e90_determinism_graph(var_hash, fb_hash, std_digest, ttc_hash, false);
    let graph_path = build_e90_determinism_graph(var_hash, fb_hash, std_digest, ttc_hash, true);

    // canonical JSON 往復した文書も用意
    let json_bytes = graph_prim.to_canonical_json().unwrap();
    let json_val: J = serde_json::from_slice(&json_bytes).unwrap();
    let graph_roundtrip = kura_engine::doc::load_value(json_val).unwrap();

    let make_inputs = |std_font: &Value| {
        BTreeMap::from([
            (
                InputId(0),
                InputValue {
                    value: bg.clone(),
                    source: bg_hash,
                },
            ),
            (
                InputId(1),
                InputValue {
                    value: font_var.clone(),
                    source: var_hash,
                },
            ),
            (
                InputId(2),
                InputValue {
                    value: font_fb.clone(),
                    source: fb_hash,
                },
            ),
            (
                InputId(3),
                InputValue {
                    value: std_font.clone(),
                    source: std_digest,
                },
            ),
            (
                InputId(4),
                InputValue {
                    value: font_ttc.clone(),
                    source: ttc_hash,
                },
            ),
        ])
    };
    let inputs_ttf = make_inputs(&font_std_ttf);
    let inputs_woff1 = make_inputs(&font_std_woff1);
    let shapes: BTreeMap<InputId, _> = inputs_ttf
        .iter()
        .map(|(&id, iv)| (id, iv.value.shape()))
        .collect();

    let render_on_fresh_engine =
        |threads: usize, g: &Graph, ins: &BTreeMap<InputId, InputValue>| -> (Digest, Vec<u8>) {
            let engine = Engine::new().unwrap();
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap();
            let out = pool.install(|| {
                let plan = engine.compile(g, &shapes).unwrap();
                engine
                    .render(&plan, ins, &NoMonitor)
                    .unwrap()
                    .outputs
                    .remove(0)
                    .value
            });
            let digest = out.digest().unwrap();
            let (png, _) = codecs
                .encode_bytes(&out, "png", &json!({ "compression": "fast" }), &NoMonitor)
                .unwrap();
            (digest, png)
        };

    // 基準：独立エンジン 1T・TTF
    let (base_digest, base_png) = render_on_fresh_engine(1, &graph_prim, &inputs_ttf);
    assert_ne!(base_digest, bg.digest().unwrap(), "描画が空振りしています");

    // 3T / 16T 独立エンジン間 1 ビット・PNG 1 バイト完全一致
    for threads in [3usize, 16] {
        let (d, png) = render_on_fresh_engine(threads, &graph_prim, &inputs_ttf);
        assert_eq!(d, base_digest, "{threads}T 出力ダイジェスト不一致");
        assert_eq!(png, base_png, "{threads}T PNG バイト列不一致");
    }

    // WOFF 1.0 由来フォント差し替えでも 1 ビット・PNG 1 バイト完全一致
    let (d_woff, png_woff) = render_on_fresh_engine(3, &graph_prim, &inputs_woff1);
    assert_eq!(d_woff, base_digest, "TTF vs WOFF1 出力ダイジェスト不一致");
    assert_eq!(png_woff, base_png, "TTF vs WOFF1 PNG バイト列不一致");

    // canonical JSON 往復文書でも 1 ビット完全一致
    let (d_rt, png_rt) = render_on_fresh_engine(3, &graph_roundtrip, &inputs_ttf);
    assert_eq!(d_rt, base_digest, "JSON 往復出力ダイジェスト不一致");
    assert_eq!(png_rt, base_png, "JSON 往復 PNG バイト列不一致");

    // 図形プリミティブ → shape_to_vector_path 変換後でも 1 ビット完全一致
    let (d_path, png_path) = render_on_fresh_engine(3, &graph_path, &inputs_ttf);
    assert_eq!(
        d_path, base_digest,
        "shape_to_vector_path 変換前後ダイジェスト不一致"
    );
    assert_eq!(
        png_path, base_png,
        "shape_to_vector_path 変換前後 PNG バイト列不一致"
    );
}
