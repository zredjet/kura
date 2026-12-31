//! M25 テキスト・シェイプ・レイヤースタイルのメモリ煙テスト。

use std::collections::BTreeMap;
use std::path::Path;

use kura_engine::codec::CodecSet;
use kura_engine::doc::{DecodeOptions, InputId, OutputId};
use kura_engine::render::InputValue;
use kura_engine::render::estimate::{EstimateSpec, Sink, Source};
use kura_engine::testgen::InputGen;
use kura_engine::{Digest, Graph, NoMonitor, Value};
use serde_json::json;

use super::audio::RESULT_MARK;
use super::batch::BUDGET_ENV;
use super::harness::*;

/// M25 段 7：常時 CI `cases()` 用の小寸図形＋レイヤー効果グラフ（単一 JPEG 入力＋角丸グラデ `outside`
/// ストローク→4 種同時 `layer.effects`＋ベジェ複合パス破線→`layer.effects`）。
pub(super) fn m25_text_shapes_small_ci_graph(w: u32, h: u32) -> Graph {
    use kura_engine::doc::{LayerRole, Node, NodeId, NodeMeta, PortRef};
    use kura_engine::ops::layer::effects::{
        DropShadowEffect, InnerGlowEffect, LayerEffectsParams, OuterGlowEffect, StrokeEffect,
        StrokePosition, effects_pad,
    };

    let mut g = Graph::new_single();
    let mut add = |op: &str,
                   v: u16,
                   params: serde_json::Value,
                   inputs: Vec<PortRef>,
                   seed: u64,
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
            seed,
            enabled: true,
            meta: role.map(|r| NodeMeta {
                name: None,
                locked: false,
                role: Some(r),
            }),
        });
        id
    };

    let sw = f64::from(w) * 0.55;
    let sh = f64::from(h) * 0.45;
    let shape_n = add(
        "shape.render",
        1,
        json!({
            "shape": { "kind": "roundedRect", "width": sw, "height": sh, "radius": 24.0 },
            "fill": {
                "kind": "linearGradient",
                "start": [0.0, 0.0],
                "end": [1.0, 1.0],
                "stops": [
                    { "offset": 0.0, "color": [250, 200, 72, 232] },
                    { "offset": 1.0, "color": [210, 68, 128, 232] }
                ]
            },
            "stroke": {
                "color": [248, 248, 255, 255],
                "width": 6.0,
                "align": "outside",
                "cap": "round",
                "join": "round"
            }
        }),
        vec![],
        1,
        Some(LayerRole::Shape),
    );
    let fx_p = LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Outside,
            width: 4,
            color: [24, 30, 46, 255],
            opacity: 96,
        }),
        drop_shadow: Some(DropShadowEffect {
            enabled: true,
            offset_x: 8,
            offset_y: 10,
            blur: 12,
            spread: 3,
            color: [8, 12, 20, 255],
            opacity: 80,
        }),
        outer_glow: Some(OuterGlowEffect {
            enabled: true,
            blur: 10,
            spread: 2,
            color: [72, 196, 255, 255],
            opacity: 72,
        }),
        inner_glow: Some(InnerGlowEffect {
            enabled: true,
            blur: 8,
            choke: 2,
            color: [255, 236, 140, 255],
            opacity: 68,
        }),
        preview_pad: None,
    };
    let [pl, pt, _, _] = effects_pad(&fx_p);
    let fx_n = add(
        "layer.effects",
        1,
        serde_json::to_value(&fx_p).unwrap(),
        vec![PortRef::Node { id: shape_n }],
        2,
        None,
    );
    let blend = add(
        "layer.blend",
        2,
        json!({
            "mode": "normal",
            "composite": "over",
            "opacity": 1.0,
            "offset": {
                "x": i64::from(w / 6) - i64::from(pl),
                "y": i64::from(h / 6) - i64::from(pt)
            }
        }),
        vec![
            PortRef::Input { id: InputId(0) },
            PortRef::Node { id: fx_n },
        ],
        3,
        None,
    );
    g.outputs[0].from = PortRef::Node { id: blend };
    g
}

/// M25 段 7：固定フォント素材＋横書き（可変軸＋補助フォールバック）＋縦書き＋大判図形＋4 種同時レイヤー効果の
/// 複合文書（通し保存およびレイヤーエディタ共用）。
pub(super) struct M25MemDoc {
    graph: Graph,
    shape_node: kura_engine::doc::NodeId,
    shape_blend: kura_engine::doc::NodeId,
    fx_node: kura_engine::doc::NodeId,
    text_node: kura_engine::doc::NodeId,
    text_blend: kura_engine::doc::NodeId,
    shape_anchor: kura_engine::geom::IPoint,
    text_anchor: kura_engine::geom::IPoint,
}

pub(super) fn m25_text_shapes_doc(
    w: u32,
    h: u32,
    var_hash: Digest,
    fb_hash: Digest,
    std_hash: Digest,
) -> M25MemDoc {
    use kura_engine::doc::{InputRole, InputSlot, LayerRole, Node, NodeId, NodeMeta, PortRef};
    use kura_engine::geom::IPoint;
    use kura_engine::ops::layer::effects::{
        DropShadowEffect, InnerGlowEffect, LayerEffectsParams, OuterGlowEffect, StrokeEffect,
        StrokePosition, effects_pad,
    };
    use kura_engine::ops::shape::render::{
        ShapeKind, ShapeRenderParams, StrokeAlign, StrokeCap, VectorStroke, shape_bounds,
    };
    use kura_engine::ops::text::render::{
        FontVariation, TextAlign, TextLayoutMode, TextRenderParams, TextStroke, WritingMode,
    };
    use kura_engine::ops::vector::{GradientStop, StrokeJoin, VectorFill};

    let mut g = Graph::new_single();
    for (idx, hash) in [var_hash, fb_hash, std_hash].into_iter().enumerate() {
        g.inputs.push(InputSlot {
            id: InputId((idx + 1) as u16),
            role: InputRole::Fixed { hash },
            decode: DecodeOptions::default(),
        });
    }
    let mut add = |op: &str,
                   v: u16,
                   params: serde_json::Value,
                   inputs: Vec<PortRef>,
                   seed: u64,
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
            seed,
            enabled: true,
            meta: role.map(|r| NodeMeta {
                name: None,
                locked: false,
                role: Some(r),
            }),
        });
        id
    };

    let scale = f64::from(w) / 6000.0;
    let large = w >= 2000;

    // 1. 大判角丸図形（グラデ塗り＋outside ストローク）→ 4 種同時 layer.effects
    let shape_p = ShapeRenderParams {
        shape: ShapeKind::RoundedRect {
            width: (2400.0 * scale).clamp(160.0, 2800.0),
            height: (1400.0 * scale).clamp(110.0, 1800.0),
            radius: (120.0 * scale).clamp(12.0, 160.0),
        },
        fill: VectorFill::LinearGradient {
            start: [0.0, 0.0],
            end: [1.0, 1.0],
            stops: vec![
                GradientStop {
                    offset: 0.0,
                    color: [248, 192, 68, 224],
                },
                GradientStop {
                    offset: 1.0,
                    color: [198, 64, 138, 224],
                },
            ],
        },
        stroke: Some(VectorStroke {
            color: [246, 248, 255, 255],
            width: (18.0 * scale).clamp(3.0, 24.0),
            align: StrokeAlign::Outside,
            cap: StrokeCap::Round,
            join: StrokeJoin::Round,
            miter_limit: 4.0,
            dash: Vec::new(),
            dash_offset: 0.0,
        }),
        scale_level: 0,
    };
    let sb = shape_bounds(&shape_p).unwrap();
    let shape_anchor = IPoint {
        x: i64::from(w / 10),
        y: i64::from(h / 2),
    };
    let shape_node = add(
        "shape.render",
        1,
        serde_json::to_value(&shape_p).unwrap(),
        vec![],
        1,
        Some(LayerRole::Shape),
    );
    let fx_p = LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Outside,
            width: if large { 14 } else { 3 },
            color: [24, 28, 42, 255],
            opacity: 96,
        }),
        drop_shadow: Some(DropShadowEffect {
            enabled: true,
            offset_x: if large { 28 } else { 6 },
            offset_y: if large { 32 } else { 8 },
            blur: if large { 36 } else { 8 },
            spread: if large { 8 } else { 2 },
            color: [8, 12, 20, 255],
            opacity: 80,
        }),
        outer_glow: Some(OuterGlowEffect {
            enabled: true,
            blur: if large { 28 } else { 6 },
            spread: if large { 6 } else { 1 },
            color: [72, 196, 255, 255],
            opacity: 72,
        }),
        inner_glow: Some(InnerGlowEffect {
            enabled: true,
            blur: if large { 22 } else { 5 },
            choke: if large { 4 } else { 1 },
            color: [255, 236, 148, 255],
            opacity: 70,
        }),
        preview_pad: None,
    };
    let [spl, spt, _, _] = effects_pad(&fx_p);
    let fx_node = add(
        "layer.effects",
        1,
        serde_json::to_value(&fx_p).unwrap(),
        vec![PortRef::Node { id: shape_node }],
        2,
        None,
    );
    let shape_blend = add(
        "layer.blend",
        2,
        json!({
            "mode": "normal",
            "composite": "over",
            "opacity": 1.0,
            "offset": {
                "x": shape_anchor.x + sb.origin_x - i64::from(spl),
                "y": shape_anchor.y + sb.origin_y - i64::from(spt)
            }
        }),
        vec![
            PortRef::Input { id: InputId(0) },
            PortRef::Node { id: fx_node },
        ],
        3,
        None,
    );

    // 2. 横書き日英混在 40 文字ボックス（可変フォント軸＋補助フォールバック）＋効果
    let text_anchor = IPoint {
        x: i64::from(w / 10),
        y: i64::from(h / 10),
    };
    let text_p = TextRenderParams {
        text: "日本語の文字組版と図形表現をKura 2026で見本描画★αβγ♠試作テスト！".into(),
        face_index: 0,
        fallback_face_indices: vec![0],
        font_size: (136.0 * scale).clamp(24.0, 180.0),
        writing_mode: WritingMode::Horizontal,
        layout: TextLayoutMode::Box,
        box_extent: Some((2600.0 * scale).clamp(240.0, 3200.0)),
        align: TextAlign::Start,
        line_height: 1.35,
        letter_spacing: 1.0,
        underline: true,
        strikethrough: false,
        variations: vec![FontVariation {
            tag: "wght".into(),
            value: 740.0,
        }],
        fill: VectorFill::LinearGradient {
            start: [0.0, 0.0],
            end: [1.0, 1.0],
            stops: vec![
                GradientStop {
                    offset: 0.0,
                    color: [255, 242, 196, 255],
                },
                GradientStop {
                    offset: 1.0,
                    color: [110, 212, 255, 255],
                },
            ],
        },
        stroke: Some(TextStroke {
            color: [18, 22, 34, 255],
            width: (6.0 * scale).clamp(1.5, 12.0),
            join: StrokeJoin::Round,
        }),
        scale_level: 0,
    };
    let text_node = add(
        "text.render",
        1,
        serde_json::to_value(&text_p).unwrap(),
        vec![
            PortRef::Input { id: InputId(1) },
            PortRef::Input { id: InputId(2) },
        ],
        4,
        Some(LayerRole::Text),
    );
    let text_fx_p = LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Outside,
            width: if large { 10 } else { 2 },
            color: [16, 20, 32, 255],
            opacity: 95,
        }),
        drop_shadow: Some(DropShadowEffect {
            enabled: true,
            offset_x: if large { 20 } else { 4 },
            offset_y: if large { 24 } else { 5 },
            blur: if large { 24 } else { 5 },
            spread: if large { 4 } else { 1 },
            color: [6, 10, 18, 255],
            opacity: 76,
        }),
        outer_glow: None,
        inner_glow: None,
        preview_pad: None,
    };
    let [tpl, tpt, _, _] = effects_pad(&text_fx_p);
    let text_fx = add(
        "layer.effects",
        1,
        serde_json::to_value(&text_fx_p).unwrap(),
        vec![PortRef::Node { id: text_node }],
        5,
        None,
    );
    let text_blend = add(
        "layer.blend",
        2,
        json!({
            "mode": "normal",
            "composite": "over",
            "opacity": 1.0,
            "offset": {
                "x": text_anchor.x - i64::from(tpl),
                "y": text_anchor.y - i64::from(tpt)
            }
        }),
        vec![
            PortRef::Node { id: shape_blend },
            PortRef::Node { id: text_fx },
        ],
        6,
        None,
    );

    // 3. 縦書き文字（vrt2/vert）
    let vert_p = TextRenderParams {
        text: "「縦書き・組版（2026）」ーKura!".into(),
        face_index: 0,
        fallback_face_indices: Vec::new(),
        font_size: (120.0 * scale).clamp(20.0, 160.0),
        writing_mode: WritingMode::Vertical,
        layout: TextLayoutMode::Box,
        box_extent: Some((2200.0 * scale).clamp(200.0, 2600.0)),
        align: TextAlign::Start,
        line_height: 1.35,
        letter_spacing: 0.0,
        underline: false,
        strikethrough: false,
        variations: Vec::new(),
        fill: VectorFill::Solid {
            color: [255, 180, 120, 255],
        },
        stroke: Some(TextStroke {
            color: [20, 16, 28, 255],
            width: (4.0 * scale).clamp(1.0, 10.0),
            join: StrokeJoin::Round,
        }),
        scale_level: 0,
    };
    let vert_node = add(
        "text.render",
        1,
        serde_json::to_value(&vert_p).unwrap(),
        vec![PortRef::Input { id: InputId(3) }],
        7,
        Some(LayerRole::Text),
    );
    let out_blend = add(
        "layer.blend",
        2,
        json!({
            "mode": "normal",
            "composite": "over",
            "opacity": 1.0,
            "offset": { "x": i64::from(w * 3 / 4), "y": i64::from(h / 10) }
        }),
        vec![
            PortRef::Node { id: text_blend },
            PortRef::Node { id: vert_node },
        ],
        8,
        None,
    );
    g.outputs[0].from = PortRef::Node { id: out_blend };

    M25MemDoc {
        graph: g,
        shape_node,
        shape_blend,
        fx_node,
        text_node,
        text_blend,
        shape_anchor,
        text_anchor,
    }
}

/// M25 段 7 共通：固定フォント＋横／縦文字＋図形＋4 種レイヤー効果文書を `EditorPath`＋`EngineRuntime` で開き、
/// レベル `level` 初期描画 → 文字更新 → 効果 4 種更新（`effects_pad` 同期）→ 図形更新 → 等倍（100% ズーム）描画後に
/// クローズし、予算使用量・予約枠とも 0 へ復帰することを検証する。
pub(super) fn run_m25_layered_editor_flow(
    rt: &kura_core::edit::EngineRuntime,
    bg_val: Value,
    level: u8,
) -> Result<(u64, u64, u64), kura_engine::EngineError> {
    use kura_engine::budget::default_reserved;
    use kura_engine::ops::layer::effects::{
        DropShadowEffect, InnerGlowEffect, LayerEffectsParams, OuterGlowEffect, StrokeEffect,
        StrokePosition, effects_pad,
    };
    use kura_engine::render::cache::FingerprintedInput;
    use kura_engine::render::estimate::EstimateSpec;
    use kura_engine::session::{Edit, NodeParamUpdate};
    use kura_engine::testing::bench::path::{EditorPath, Step};
    use kura_engine::testing::font_gen::{FontPreset, generate_font_value};

    let (bw, bh) = match &bg_val {
        Value::Image(im) => (im.px.width(), im.px.height()),
        _ => {
            return Err(kura_engine::EngineError::Internal(
                "背景値が画像ではありません".into(),
            ));
        }
    };
    let font_var = generate_font_value(FontPreset::Variable)?;
    let font_fb = generate_font_value(FontPreset::FallbackExtra)?;
    let font_std = generate_font_value(FontPreset::Standard)?;
    let var_hash = font_var.digest()?;
    let fb_hash = font_fb.digest()?;
    let std_hash = font_std.digest()?;

    let doc = m25_text_shapes_doc(bw, bh, var_hash, fb_hash, std_hash);
    let inputs = BTreeMap::from([
        (
            InputId(0),
            FingerprintedInput::new(bg_val, Digest([0x85; 32]))?,
        ),
        (InputId(1), FingerprintedInput::new(font_var, var_hash)?),
        (InputId(2), FingerprintedInput::new(font_fb, fb_hash)?),
        (InputId(3), FingerprintedInput::new(font_std, std_hash)?),
    ]);
    let want = default_reserved(rt.budget().total());
    rt.budget().set_reserved(want)?;

    let run_inner = || -> Result<u64, kura_engine::EngineError> {
        let mut ed =
            rt.preview(|e| EditorPath::open(e, &doc.graph, inputs, want, Some(doc.text_node)))?;
        let mut lease = rt.open_cache(ed.cache_mut(), want)?;
        let mut max_need = 0u64;

        let render_lv = |ed: &mut EditorPath,
                         lease: &mut kura_engine::render::estimate::CacheLease,
                         max_need: &mut u64,
                         lv: u8|
         -> Result<(), kura_engine::EngineError> {
            rt.preview(|e| ed.plan_view(e, lv))?;
            let (plan, ins, cache) = ed.view_parts();
            let held = cache.bytes();
            let spec = EstimateSpec::new(0).all_inputs(plan, Source::Held);
            let est = rt.admit_preview(plan, spec, ins, cache, lease)?;
            *max_need = (*max_need).max(held.saturating_add(est.peak));
            let _ = rt.preview(|e| ed.render_view(e, &NoMonitor))?;
            lease.settle(ed.cache_mut())?;
            Ok(())
        };

        // 1. レベル `level` 初期表示
        render_lv(&mut ed, &mut lease, &mut max_need, level)?;

        // 2. 文字レイヤー更新（fontSize + offset）
        let scale = f64::from(bw) / 6000.0;
        let large = bw >= 2000;
        rt.preview(|e| {
            ed.apply(
                e,
                Step::Preview(Edit::SetMultiParams {
                    updates: vec![
                        NodeParamUpdate {
                            node: doc.text_node,
                            key: "fontSize".into(),
                            value: json!((148.0 * scale).clamp(28.0, 200.0)),
                        },
                        NodeParamUpdate {
                            node: doc.text_blend,
                            key: "offset".into(),
                            value: json!({
                                "x": doc.text_anchor.x,
                                "y": doc.text_anchor.y
                            }),
                        },
                    ],
                }),
            )
        })?;
        render_lv(&mut ed, &mut lease, &mut max_need, level)?;

        // 3. 4 種同時レイヤー効果更新（effects_pad 0 ドリフト同期）
        let fx2 = LayerEffectsParams {
            stroke: Some(StrokeEffect {
                enabled: true,
                position: StrokePosition::Outside,
                width: if large { 18 } else { 4 },
                color: [240, 250, 255, 255],
                opacity: 98,
            }),
            drop_shadow: Some(DropShadowEffect {
                enabled: true,
                offset_x: if large { 36 } else { 8 },
                offset_y: if large { 40 } else { 10 },
                blur: if large { 44 } else { 10 },
                spread: if large { 10 } else { 2 },
                color: [10, 14, 24, 255],
                opacity: 82,
            }),
            outer_glow: Some(OuterGlowEffect {
                enabled: true,
                blur: if large { 34 } else { 8 },
                spread: if large { 8 } else { 2 },
                color: [96, 220, 255, 255],
                opacity: 76,
            }),
            inner_glow: Some(InnerGlowEffect {
                enabled: true,
                blur: if large { 26 } else { 6 },
                choke: if large { 6 } else { 2 },
                color: [255, 240, 160, 255],
                opacity: 74,
            }),
            preview_pad: None,
        };
        let [pl, pt, _, _] = effects_pad(&fx2);
        rt.preview(|e| {
            ed.apply(
                e,
                Step::Preview(Edit::SetMultiParams {
                    updates: vec![
                        NodeParamUpdate {
                            node: doc.fx_node,
                            key: "stroke".into(),
                            value: serde_json::to_value(&fx2.stroke).unwrap(),
                        },
                        NodeParamUpdate {
                            node: doc.fx_node,
                            key: "dropShadow".into(),
                            value: serde_json::to_value(&fx2.drop_shadow).unwrap(),
                        },
                        NodeParamUpdate {
                            node: doc.fx_node,
                            key: "outerGlow".into(),
                            value: serde_json::to_value(&fx2.outer_glow).unwrap(),
                        },
                        NodeParamUpdate {
                            node: doc.fx_node,
                            key: "innerGlow".into(),
                            value: serde_json::to_value(&fx2.inner_glow).unwrap(),
                        },
                        NodeParamUpdate {
                            node: doc.shape_blend,
                            key: "offset".into(),
                            value: json!({
                                "x": doc.shape_anchor.x - i64::from(pl),
                                "y": doc.shape_anchor.y - i64::from(pt)
                            }),
                        },
                    ],
                }),
            )
        })?;
        render_lv(&mut ed, &mut lease, &mut max_need, level)?;

        // 4. 図形パラメータ更新
        rt.preview(|e| {
            ed.apply(
                e,
                Step::Preview(Edit::SetParam {
                    node: doc.shape_node,
                    key: "shape".into(),
                    value: json!({
                        "kind": "roundedRect",
                        "width": (2520.0 * scale).clamp(170.0, 2900.0),
                        "height": (1460.0 * scale).clamp(120.0, 1900.0),
                        "radius": (140.0 * scale).clamp(16.0, 180.0)
                    }),
                }),
            )
        })?;
        render_lv(&mut ed, &mut lease, &mut max_need, level)?;

        // 5. 等倍（100% ズーム、レベル 0）表示まで通して解放を検証する
        if level > 0 {
            render_lv(&mut ed, &mut lease, &mut max_need, 0)?;
        }

        Ok(max_need)
    };

    let res = run_inner();
    let _ = rt.budget().set_reserved(0);
    let max_need = res?;
    let usage = rt.budget().usage()?;
    Ok((max_need, rt.budget().used()?, usage.reserved))
}

/// M25 段 7（NFR-17・E90）：小寸通し保存（固定フォント＋横／縦文字＋図形＋4 種同時効果）および
/// 小寸レイヤーエディタでのクローズ後予算 0 復帰（`0 / 0 B`）と狭予算 `Limit` 安全拒否の常時スモーク。
pub(super) fn m25_text_shapes_small_smoke() {
    use kura_core::edit::{EngineRuntime, RuntimeConfig};
    use kura_engine::testing::font_gen::{FontPreset, generate_font_value};

    let bg = InputGen::Photo {
        w: 512,
        h: 384,
        seed: 251,
    }
    .generate()
    .unwrap();
    let rt = EngineRuntime::new(&RuntimeConfig {
        preview_threads: Some(2),
        bulk_threads: Some(TASKS),
        budget: Some(256 * MIB),
        ..RuntimeConfig::default()
    })
    .unwrap();

    // 1. レイヤーエディタ（終了後 0/0 B）
    let (max_need, used_after, reserved_after) =
        run_m25_layered_editor_flow(&rt, bg.clone(), 0).unwrap();
    assert!(max_need > 0);
    assert_eq!(used_after, 0, "エディタ終了後に予算使用量が戻っていません");
    assert_eq!(
        reserved_after, 0,
        "エディタ終了後に予約枠が解放されていません"
    );

    // 2. 通し保存経路
    let font_var = generate_font_value(FontPreset::Variable).unwrap();
    let font_fb = generate_font_value(FontPreset::FallbackExtra).unwrap();
    let font_std = generate_font_value(FontPreset::Standard).unwrap();
    let var_hash = font_var.digest().unwrap();
    let fb_hash = font_fb.digest().unwrap();
    let std_hash = font_std.digest().unwrap();
    let doc = m25_text_shapes_doc(512, 384, var_hash, fb_hash, std_hash);
    let shapes = BTreeMap::from([
        (InputId(0), bg.shape()),
        (InputId(1), font_var.shape()),
        (InputId(2), font_fb.shape()),
        (InputId(3), font_std.shape()),
    ]);
    let plan = rt.bulk(|e| e.compile(&doc.graph, &shapes)).unwrap();
    let spec = EstimateSpec::new(TASKS as u64)
        .digests(true)
        .all_inputs(&plan, Source::Held);
    let admission = rt.admit_bulk(&plan, spec, &NoMonitor).unwrap();
    let inputs = BTreeMap::from([
        (
            InputId(0),
            InputValue {
                value: bg.clone(),
                source: Digest([0x86; 32]),
            },
        ),
        (
            InputId(1),
            InputValue {
                value: font_var,
                source: var_hash,
            },
        ),
        (
            InputId(2),
            InputValue {
                value: font_fb,
                source: fb_hash,
            },
        ),
        (
            InputId(3),
            InputValue {
                value: font_std,
                source: std_hash,
            },
        ),
    ]);
    let rendered = rt.bulk(|e| e.render(&plan, &inputs, &NoMonitor)).unwrap();
    assert!(!rendered.outputs.is_empty());
    drop(admission.lease);
    assert_eq!(rt.budget().used().unwrap(), 0);

    // 3. 狭予算（1 MiB）でレイヤーエディタ・通し保存とも落ちずに EngineError::Limit で安全拒否され 0/0 B へ戻る
    let tight = EngineRuntime::new(&RuntimeConfig {
        preview_threads: Some(2),
        bulk_threads: Some(TASKS),
        budget: Some(MIB),
        ..RuntimeConfig::default()
    })
    .unwrap();
    let err_ed = run_m25_layered_editor_flow(&tight, bg, 0).unwrap_err();
    assert!(
        matches!(err_ed, kura_engine::EngineError::Limit(_)),
        "{err_ed:?}"
    );
    assert_eq!(tight.budget().used().unwrap(), 0);
    assert_eq!(tight.budget().usage().unwrap().reserved, 0);

    let spec_tight = EstimateSpec::new(TASKS as u64)
        .digests(true)
        .all_inputs(&plan, Source::Held);
    let err_bulk = tight.admit_bulk(&plan, spec_tight, &NoMonitor).unwrap_err();
    assert!(
        matches!(err_bulk, kura_engine::EngineError::Limit(_)),
        "{err_bulk:?}"
    );
    assert_eq!(tight.budget().used().unwrap(), 0);
}

/// M25 段 7：24MP 文字＋図形＋4 種レイヤー効果（通し保存＋レイヤーエディタ＋狭予算拒否）子プロセス
/// （`photo_24mp_m25_text_shapes_stays_within_budget` が起動）。
pub(super) fn m25_text_shapes_child() {
    use kura_core::edit::{EngineRuntime, RuntimeConfig};
    use kura_engine::testing::font_gen::{FontPreset, generate_font_value};

    let (Some(stage), Some(file)) = (std::env::var(CASE_ENV).ok(), std::env::var_os(FILE_ENV))
    else {
        return;
    };
    let budget_bytes: u64 = std::env::var(BUDGET_ENV)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(4096 * MIB);
    if stage == "base" {
        return;
    }
    let photo_path = Path::new(&file);
    let codecs = CodecSet::pinned();
    let rt = EngineRuntime::new(&RuntimeConfig {
        preview_threads: Some(TASKS),
        bulk_threads: Some(TASKS),
        budget: Some(budget_bytes),
        ..RuntimeConfig::default()
    })
    .unwrap();
    let limits = rt.bulk(|e| e.limits().clone());
    let t0 = std::time::Instant::now();

    match stage.as_str() {
        "full-save" | "tight-save" => {
            let font_var = generate_font_value(FontPreset::Variable).unwrap();
            let font_fb = generate_font_value(FontPreset::FallbackExtra).unwrap();
            let font_std = generate_font_value(FontPreset::Standard).unwrap();
            let var_hash = font_var.digest().unwrap();
            let fb_hash = font_fb.digest().unwrap();
            let std_hash = font_std.digest().unwrap();
            let doc = m25_text_shapes_doc(6000, 4000, var_hash, fb_hash, std_hash);
            let (shape0, _) = codecs
                .shape_path(photo_path, "jpeg", &DecodeOptions::default(), &limits)
                .unwrap();
            let shapes = BTreeMap::from([
                (InputId(0), shape0),
                (InputId(1), font_var.shape()),
                (InputId(2), font_fb.shape()),
                (InputId(3), font_std.shape()),
            ]);
            let plan = rt.bulk(|e| e.compile(&doc.graph, &shapes)).unwrap();
            let file_len = std::fs::metadata(photo_path).unwrap().len();
            let png_opts = json!({ "compression": "fast" });
            let spec = EstimateSpec::new(TASKS as u64)
                .digests(true)
                .input(
                    InputId(0),
                    Source::Decode {
                        codecs: &codecs,
                        format: "jpeg",
                    },
                )
                .input_len(InputId(0), file_len)
                .input(InputId(1), Source::Held)
                .input(InputId(2), Source::Held)
                .input(InputId(3), Source::Held)
                .output(
                    OutputId(0),
                    Sink::Encode {
                        codecs: &codecs,
                        format: "png",
                        opts: &png_opts,
                    },
                );
            let admit = rt.admit_bulk(&plan, spec, &NoMonitor);
            if stage == "tight-save" {
                let err = admit.unwrap_err();
                assert!(matches!(err, kura_engine::EngineError::Limit(_)), "{err:?}");
                assert_eq!(rt.budget().used().unwrap(), 0);
                println!(
                    "{RESULT_MARK}{}",
                    json!({
                        "rejected": "Limit",
                        "used_after": rt.budget().used().unwrap(),
                        "seconds": t0.elapsed().as_secs_f64(),
                    })
                );
                return;
            }
            let admission = admit.expect("4 GiB 予算内で受理される");
            let est_peak = admission.estimate.peak;
            let (val, _) = codecs
                .decode_path(
                    photo_path,
                    "jpeg",
                    &DecodeOptions::default(),
                    &limits,
                    &NoMonitor,
                )
                .unwrap();
            let inputs = BTreeMap::from([
                (
                    InputId(0),
                    InputValue {
                        value: val,
                        source: Digest([0x45; 32]),
                    },
                ),
                (
                    InputId(1),
                    InputValue {
                        value: font_var,
                        source: var_hash,
                    },
                ),
                (
                    InputId(2),
                    InputValue {
                        value: font_fb,
                        source: fb_hash,
                    },
                ),
                (
                    InputId(3),
                    InputValue {
                        value: font_std,
                        source: std_hash,
                    },
                ),
            ]);
            let rendered = rt.bulk(|e| e.render(&plan, &inputs, &NoMonitor)).unwrap();
            let (png_bytes, _) = codecs
                .encode_bytes(&rendered.outputs[0].value, "png", &png_opts, &NoMonitor)
                .unwrap();
            drop(admission.lease);
            assert_eq!(rt.budget().used().unwrap(), 0);
            println!(
                "{RESULT_MARK}{}",
                json!({
                    "est_peak": est_peak,
                    "out_bytes": png_bytes.len(),
                    "used_after": rt.budget().used().unwrap(),
                    "seconds": t0.elapsed().as_secs_f64(),
                })
            );
        }
        "editor-layered" | "tight-editor" => {
            let (bg_val, _) = codecs
                .decode_path(
                    photo_path,
                    "jpeg",
                    &DecodeOptions::default(),
                    &limits,
                    &NoMonitor,
                )
                .unwrap();
            let res = run_m25_layered_editor_flow(&rt, bg_val, 2);
            if stage == "tight-editor" {
                let err = res.unwrap_err();
                assert!(matches!(err, kura_engine::EngineError::Limit(_)), "{err:?}");
                assert_eq!(rt.budget().used().unwrap(), 0);
                assert_eq!(rt.budget().usage().unwrap().reserved, 0);
                println!(
                    "{RESULT_MARK}{}",
                    json!({
                        "rejected": "Limit",
                        "used_after": rt.budget().used().unwrap(),
                        "reserved_after": rt.budget().usage().unwrap().reserved,
                        "seconds": t0.elapsed().as_secs_f64(),
                    })
                );
                return;
            }
            let (max_need, used_after, reserved_after) =
                res.expect("4 GiB 予算内で 24MP 文字・図形・効果レイヤーエディタが通る");
            assert_eq!(used_after, 0);
            assert_eq!(reserved_after, 0);
            println!(
                "{RESULT_MARK}{}",
                json!({
                    "max_need": max_need,
                    "used_after": used_after,
                    "reserved_after": reserved_after,
                    "seconds": t0.elapsed().as_secs_f64(),
                })
            );
        }
        other => panic!("unknown stage: {other}"),
    }
}

/// M25 段 7（NFR-17・E90）：24MP 写真（6000×4000）に対する通し保存
/// （固定フォント素材＋横／縦文字＋大判図形＋4 種同時レイヤー効果）および
/// 24MP レイヤーエディタ（レベル 2 編集 3 操作＋100% 等倍ズーム）の実測メモリフットプリントが
/// 4 GiB 予算内かつ `見積もり × 1.25 + 4 MiB` 以下であり、
/// クローズ後に予算使用量・予約枠とも 0 へ復帰し、
/// 狭予算 128 MiB では落ちずに `EngineError::Limit` となることを検証する。
/// `MallocSpaceEfficient=1 cargo test --release -p kura-devtools mem_smoke::tests::photo_24mp_m25_text_shapes_stays_within_budget -- --ignored --nocapture`
pub(super) fn photo_24mp_m25_text_shapes_stays_within_budget() {
    const GIB: u64 = 1 << 30;
    let dir = tempfile::tempdir().unwrap();
    let photo = InputGen::Photo {
        w: 6000,
        h: 4000,
        seed: 45,
    }
    .generate()
    .unwrap();
    let (jpeg, _) = CodecSet::pinned()
        .encode_bytes(&photo, "jpeg", &json!({ "quality": 90 }), &NoMonitor)
        .unwrap();
    let src_path = dir.path().join("photo_24mp_m25.jpg");
    std::fs::write(&src_path, &jpeg).unwrap();
    drop(photo);
    drop(jpeg);

    let exe = std::env::current_exe().unwrap();
    let run = |stage: &str, budget: u64| -> Option<(u64, serde_json::Value)> {
        let out = time_l()
            .arg(&exe)
            .args([
                "--exact",
                "mem_smoke::tests::m25_text_shapes_child",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
                "-q",
            ])
            .env(CASE_ENV, stage)
            .env(FILE_ENV, &src_path)
            .env(BUDGET_ENV, budget.to_string())
            .output()
            .ok()?;
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        let footprint = stderr
            .lines()
            .find(|l| l.contains("peak memory footprint"))
            .and_then(|l| l.split_whitespace().next())
            .and_then(|n| n.parse().ok())?;
        assert!(out.status.success(), "{stage}: {stderr}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let got = stdout
            .lines()
            .find_map(|l| l.strip_prefix(RESULT_MARK))
            .and_then(|l| serde_json::from_str(l).ok())
            .unwrap_or_else(|| json!({}));
        Some((footprint, got))
    };

    let Some((base, _)) = run("base", 4 * GIB) else {
        eprintln!("/usr/bin/time -l が使えないため M25 24MP 実測を見送ります");
        return;
    };

    // 1. 24MP 通し保存（固定フォント＋横／縦文字＋大判図形＋4 種同時レイヤー効果）
    {
        let (peak, got) = run("full-save", 4 * GIB).unwrap();
        let used = peak.saturating_sub(base);
        let est_peak = got["est_peak"].as_u64().unwrap_or(0);
        let limit = bound(est_peak);
        eprintln!(
            "24MP 文字・図形・効果通し保存（固定フォント＋横／縦文字＋図形＋4 効果同時、予算 4 GiB）: 通し {:.1} MiB（基準 {:.1} MiB）・見積 {:.1} MiB・上限 {:.1} MiB・終了後使用 {} B・{:.2} 秒",
            mib(used),
            mib(base),
            mib(est_peak),
            mib(limit),
            got["used_after"].as_u64().unwrap_or(u64::MAX),
            got["seconds"].as_f64().unwrap_or(0.0),
        );
        assert!(used <= 4 * GIB, "full-save: {:.1} MiB > 4 GiB", mib(used));
        assert!(
            used <= limit,
            "full-save: {:.1} MiB > 見積上限 {:.1} MiB",
            mib(used),
            mib(limit)
        );
        assert_eq!(got["used_after"].as_u64(), Some(0));
    }

    // 2. 24MP レイヤーエディタ（レベル 2 編集 3 操作＋100% 等倍ズーム）
    {
        let (peak, got) = run("editor-layered", 4 * GIB).unwrap();
        let used = peak.saturating_sub(base);
        let max_need = got["max_need"].as_u64().unwrap_or(0);
        let limit = bound(max_need);
        eprintln!(
            "24MP 文字・図形・効果レイヤーエディタ（レベル 2 編集 3 操作＋等倍ズーム、予算 4 GiB）: 通し {:.1} MiB（基準 {:.1} MiB）・見積最大 {:.1} MiB・上限 {:.1} MiB・終了後使用/予約枠 {}/{} B・{:.2} 秒",
            mib(used),
            mib(base),
            mib(max_need),
            mib(limit),
            got["used_after"].as_u64().unwrap_or(u64::MAX),
            got["reserved_after"].as_u64().unwrap_or(u64::MAX),
            got["seconds"].as_f64().unwrap_or(0.0),
        );
        assert!(
            used <= 4 * GIB,
            "editor-layered: {:.1} MiB > 4 GiB",
            mib(used)
        );
        assert!(
            used <= limit,
            "editor-layered: {:.1} MiB > 見積上限 {:.1} MiB",
            mib(used),
            mib(limit)
        );
        assert_eq!(got["used_after"].as_u64(), Some(0));
        assert_eq!(got["reserved_after"].as_u64(), Some(0));
    }

    // 3. 狭予算 128 MiB での安全拒否（通し保存・レイヤーエディタ双方）
    for (stage, label) in [
        ("tight-save", "24MP 文字・図形・効果通し保存 狭予算 128 MiB"),
        (
            "tight-editor",
            "24MP 文字・図形・効果レイヤーエディタ 狭予算 128 MiB",
        ),
    ] {
        let (tight_peak, tight_got) = run(stage, 128 * MIB).unwrap();
        let tight_used = tight_peak.saturating_sub(base);
        eprintln!(
            "{label}: 結果 {}・ピーク {:.1} MiB・終了後使用 {} B・{:.2} 秒",
            tight_got["rejected"],
            mib(tight_used),
            tight_got["used_after"].as_u64().unwrap_or(u64::MAX),
            tight_got["seconds"].as_f64().unwrap_or(0.0),
        );
        assert_eq!(tight_got["rejected"], "Limit");
        assert_eq!(tight_got["used_after"].as_u64(), Some(0));
    }
}
