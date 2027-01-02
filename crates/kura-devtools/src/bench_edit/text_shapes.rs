//! `bench edit` の文字・図形・レイヤー効果（M25 段 7。`--group text_shapes`。docs/editing.md §25.7〜§25.9・requirements.md NFR-11・NFR-16）：
//!
//! - NFR-11（合成 24MP 写真 `6000×4000` のレベル 2 プレビュー `1500×1000`、`p95 ≤ 25 ms`）：
//!   1. `photo-text-box-horiz-40ch`：日英混在 40 字横書きボックス折り返し（グラデ塗り＋外側縁取り、`SetMultiParams` で `text.render`＋`layer.blend.offset` 同期）
//!   2. `photo-text-vertical`：日英混在縦書き文字（`vertical`・`vrt2`/`vert`、`SetMultiParams` で `text.render`＋`layer.blend.offset` 同期）
//!   3. `photo-text-layers10-top`：10 層レイヤー文書・最上段文字レイヤー（主＋補助フォントフォールバック）編集（下層メインチェーンキャッシュピン保持 `misses <= 2`）
//!   4. `photo-shape-grad-outside`：図形プリミティブ（大判グラデ塗り＋`outside` ストローク、`SetMultiParams` で `shape.render`＋`layer.blend.offset` 同期）
//!   5. `photo-shape-bezier16-dash`：自由 3 次ベジェ複合パス（16 頂点・`evenOdd`＋破線ストローク、`SetMultiParams` で `shape.render`＋`layer.blend.offset` 同期）
//!   6. `photo-effects-all4-sync`：レイヤー効果 4 種同時（境界線＋ドロップシャドウ＋外側光彩＋内側光彩、`SetMultiParams` で `layer.effects`＋`layer.blend.offset` `effects_pad` 同期、`misses <= 2`）
//!   7. `photo-text-shape-effects-chain`：文字＋`layer.effects` 連結ブランチの編集 1 操作（下層に図形＋効果レイヤーをキャッシュ保持、`misses <= 3`）
//! - NFR-16：全 7 ケースを判定スレッド数のエディタ経路 ⇔ 別エンジン・キャッシュなし一括経路（1・3・16 スレッド＋固定 PNG 1 バイト一致）で照合。

use std::collections::BTreeMap;
use std::sync::Arc;

use kura_engine::Digest;
use kura_engine::doc::{
    Graph, InputId, InputRole, InputSlot, LayerRole, Node, NodeId, NodeMeta, PortRef,
};
use kura_engine::font_gen::{FontPreset, generate_font_value};
use kura_engine::geom::IPoint;
use kura_engine::ops::layer::effects::{
    DropShadowEffect, InnerGlowEffect, LayerEffectsParams, OuterGlowEffect, StrokeEffect,
    StrokePosition, effects_pad,
};
use kura_engine::ops::shape::render::{
    BezierNode, ShapeKind, ShapeRenderParams, StrokeAlign, StrokeCap, VectorFillRule, VectorPath,
    VectorStroke, VectorSubpath, shape_bounds,
};
use kura_engine::ops::text::render::{
    TextAlign, TextLayoutMode, TextRenderParams, TextStroke, WritingMode, text_layout_metrics,
};
use kura_engine::ops::vector::{GradientStop, StrokeJoin, VectorFill};
use kura_engine::render::cache::FingerprintedInput;
use kura_engine::render::delta::OutputChange;
use kura_engine::session::{Edit, NodeParamUpdate};
use kura_engine::testgen::InputGen;
use kura_engine::value::{FontData, PixelFormat};
use kura_engine::{EngineError, Limits, Value};
use kura_test_support::testing::bench::cases::{EditFn, PHOTO_LEVEL};
use kura_test_support::testing::bench::path::Step;
use kura_test_support::testing::bench::{PHOTO_FALLBACK, measure};
use serde_json::{Value as J, json};

use super::editor::{Editor, check_paths};
use super::report::Record;
use super::{Ctx, clock, load1};

const MIB: f64 = (1u64 << 20) as f64;
const SWEEP_CYCLE: usize = 79;

/// `font_gen::FontPreset::Standard` に全文字収録されている日英混在 40 文字（`.notdef` 0 件）。
const HORIZ_40CH: &str = "日本語の文字組版と図形表現をKura 2026で見本描画する試作テスト！ABCD";

/// `vrt2`/`vert` 対象約物（「」・（）ー）を含む日英混在縦書き文字列。
const VERT_MIXED: &str = "「縦書き・組版（2026）」\n日本語と見本描画ーKura!";

/// 主フォント＋補助フォント（`αβγ★♠`）混在文字列。
const FALLBACK_MIXED: &str = "見本表現 Kura 2026 ★αβγ♠ 組版テスト";

fn at(case: &str) -> impl Fn(EngineError) -> String + '_ {
    move |e| format!("{case}: {e}")
}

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

fn font_ref(v: &Value) -> Result<&FontData, String> {
    match v {
        Value::Font(f) => Ok(f.as_ref()),
        _ => Err("合成フォント値が Font ではありません".into()),
    }
}

fn text_origin(params: &TextRenderParams, fonts: &[&FontData]) -> Result<(i64, i64), String> {
    let m = text_layout_metrics(params, fonts, &Limits::default()).map_err(|e| e.to_string())?;
    Ok((m.origin_x, m.origin_y))
}

fn shape_origin(params: &ShapeRenderParams) -> Result<(i64, i64), String> {
    let b = shape_bounds(params).map_err(|e| e.to_string())?;
    Ok((b.origin_x, b.origin_y))
}

/// 1 ステップ分の `SetMultiParams`（ノード本体の全キー＋`layer.blend.offset` 同期）を組み立てる。
fn make_sync_edit(node: NodeId, params: J, blend: NodeId, offset: IPoint) -> Result<Edit, String> {
    let map = params
        .as_object()
        .ok_or_else(|| "ノード引数が JSON オブジェクトではありません".to_string())?;
    let mut updates = Vec::with_capacity(map.len() + 1);
    for (k, v) in map {
        updates.push(NodeParamUpdate {
            node,
            key: k.clone(),
            value: v.clone(),
        });
    }
    updates.push(NodeParamUpdate {
        node: blend,
        key: "offset".into(),
        value: json!({ "x": offset.x, "y": offset.y }),
    });
    Ok(Edit::SetMultiParams { updates })
}

/// `step = 0` が初期値、`step >= 1` は `1..=SWEEP_CYCLE` を巡回して初期値へ戻らない。
fn step_k(step: usize) -> usize {
    if step == 0 {
        0
    } else {
        1 + ((step - 1) % SWEEP_CYCLE)
    }
}

fn precomputed_edit(edits: Vec<Edit>) -> EditFn {
    let edits = Arc::new(edits);
    Arc::new(move |i| {
        let idx = i % edits.len();
        edits[idx].clone()
    })
}

/// ケース 1：`text.render` 日英混在 40 字横書きボックス折り返し（グラデ塗り＋外側縁取り）。
fn horiz_40ch_params(w: u32, step: usize) -> TextRenderParams {
    let k = step_k(step) as f64;
    let scale = f64::from(w) / 6000.0;
    let base_fs = (140.0 * scale).clamp(24.0, 220.0);
    let fs = (base_fs + k * (0.8 * scale).max(0.25)).clamp(12.0, 320.0);
    let base_box = (2600.0 * scale).clamp(56.0, 4200.0);
    let box_extent = (base_box - k * (4.0 * scale).max(0.25)).clamp(36.0, 4600.0);
    let stroke_w = (6.0 * scale).clamp(1.2, 24.0);
    let r0 = (255.0 - k * 2.0).clamp(40.0, 255.0) as u8;
    let g0 = (160.0 + k).clamp(40.0, 255.0) as u8;
    let b1 = (240.0 - k * 1.5).clamp(40.0, 255.0) as u8;
    TextRenderParams {
        text: HORIZ_40CH.into(),
        face_index: 0,
        fallback_face_indices: Vec::new(),
        font_size: fs,
        writing_mode: WritingMode::Horizontal,
        layout: TextLayoutMode::Box,
        box_extent: Some(box_extent),
        align: TextAlign::Start,
        line_height: 1.35,
        letter_spacing: k * (0.25 * scale).max(0.05),
        underline: false,
        strikethrough: false,
        variations: Vec::new(),
        fill: VectorFill::LinearGradient {
            start: [0.0, 0.0],
            end: [1.0, 1.0],
            stops: vec![
                GradientStop {
                    offset: 0.0,
                    color: [r0, g0, 72, 255],
                },
                GradientStop {
                    offset: 1.0,
                    color: [84, 128, b1, 255],
                },
            ],
        },
        stroke: Some(TextStroke {
            color: [18, 22, 34, 255],
            width: stroke_w,
            join: StrokeJoin::Round,
        }),
        scale_level: 0,
    }
}

/// ケース 2：`text.render` 日英混在縦書き（`vrt2`/`vert`）。
fn vert_mixed_params(h: u32, step: usize) -> TextRenderParams {
    let k = step_k(step) as f64;
    let scale = f64::from(h) / 4000.0;
    let base_fs = (132.0 * scale).clamp(20.0, 200.0);
    let fs = (base_fs + k * (0.75 * scale).max(0.25)).clamp(12.0, 280.0);
    let box_extent = ((2600.0 * scale) - k * (3.0 * scale).max(0.2)).clamp(40.0, 3400.0);
    let stroke_w = (5.0 * scale).clamp(1.0, 20.0);
    let c_r = (245.0 - k * 2.0).clamp(40.0, 255.0) as u8;
    let c_g = (90.0 + k * 2.0).clamp(40.0, 255.0) as u8;
    let c_b = (120.0 + k * 1.5).clamp(40.0, 255.0) as u8;
    TextRenderParams {
        text: VERT_MIXED.into(),
        face_index: 0,
        fallback_face_indices: Vec::new(),
        font_size: fs,
        writing_mode: WritingMode::Vertical,
        layout: TextLayoutMode::Box,
        box_extent: Some(box_extent),
        align: TextAlign::Start,
        line_height: 1.4,
        letter_spacing: k * (0.2 * scale).max(0.05),
        underline: true,
        strikethrough: false,
        variations: Vec::new(),
        fill: VectorFill::Solid {
            color: [c_r, c_g, c_b, 255],
        },
        stroke: Some(TextStroke {
            color: [12, 16, 28, 255],
            width: stroke_w,
            join: StrokeJoin::Round,
        }),
        scale_level: 0,
    }
}

/// ケース 3：10 層最上段文字レイヤー（主＋補助フォントフォールバック）。
fn layers10_text_params(w: u32, step: usize) -> TextRenderParams {
    let k = step_k(step) as f64;
    let scale = f64::from(w) / 6000.0;
    let fs = ((128.0 * scale).clamp(22.0, 200.0) + k * (0.7 * scale).max(0.25)).clamp(12.0, 280.0);
    let box_extent = (2400.0 * scale).clamp(52.0, 3600.0);
    let c_r = (70.0 + k * 2.0).clamp(40.0, 255.0) as u8;
    let c_g = (230.0 - k * 1.8).clamp(40.0, 255.0) as u8;
    let c_b = (250.0 - k * 1.2).clamp(40.0, 255.0) as u8;
    TextRenderParams {
        text: FALLBACK_MIXED.into(),
        face_index: 0,
        fallback_face_indices: vec![0],
        font_size: fs,
        writing_mode: WritingMode::Horizontal,
        layout: TextLayoutMode::Box,
        box_extent: Some(box_extent),
        align: TextAlign::Center,
        line_height: 1.3,
        letter_spacing: k * (0.2 * scale).max(0.05),
        underline: false,
        strikethrough: false,
        variations: Vec::new(),
        fill: VectorFill::Solid {
            color: [c_r, c_g, c_b, 255],
        },
        stroke: Some(TextStroke {
            color: [20, 24, 36, 255],
            width: (5.0 * scale).clamp(1.0, 16.0),
            join: StrokeJoin::Round,
        }),
        scale_level: 0,
    }
}

/// ケース 4：大判角丸図形プリミティブ（線形グラデーション＋`outside` ストローク）。
fn shape_grad_outside_params(w: u32, h: u32, step: usize) -> ShapeRenderParams {
    let k = step_k(step) as f64;
    let scale = f64::from(w) / 6000.0;
    let sw = (f64::from(w) * 0.52 + k * (6.0 * scale).max(0.2)).clamp(24.0, f64::from(w) * 0.78);
    let sh = (f64::from(h) * 0.48 + k * (4.0 * scale).max(0.15)).clamp(20.0, f64::from(h) * 0.76);
    let radius =
        ((160.0 * scale).clamp(4.0, 220.0) + k * (1.2 * scale).max(0.1)).min(sw.min(sh) * 0.45);
    let stroke_w = ((20.0 * scale).clamp(2.0, 36.0) + k * (0.25 * scale).max(0.05)).min(80.0);
    let r0 = (240.0 - k * 2.0).clamp(40.0, 255.0) as u8;
    let g1 = (80.0 + k * 2.0).clamp(40.0, 255.0) as u8;
    let b2 = (220.0 - k * 1.6).clamp(40.0, 255.0) as u8;
    ShapeRenderParams {
        shape: ShapeKind::RoundedRect {
            width: sw,
            height: sh,
            radius,
        },
        fill: VectorFill::LinearGradient {
            start: [0.0, 0.0],
            end: [1.0, 1.0],
            stops: vec![
                GradientStop {
                    offset: 0.0,
                    color: [r0, 110, 68, 224],
                },
                GradientStop {
                    offset: 0.5,
                    color: [110, g1, 210, 224],
                },
                GradientStop {
                    offset: 1.0,
                    color: [44, 188, b2, 224],
                },
            ],
        },
        stroke: Some(VectorStroke {
            color: [248, 244, 232, 255],
            width: stroke_w,
            align: StrokeAlign::Outside,
            cap: StrokeCap::Round,
            join: StrokeJoin::Round,
            miter_limit: 4.0,
            dash: Vec::new(),
            dash_offset: 0.0,
        }),
        scale_level: 0,
    }
}

/// ケース 5：16 頂点自由 3 次ベジェ複合パス（外側 10 頂点＋内側抜き 6 頂点、`evenOdd`＋破線ストローク）。
fn shape_bezier16_dash_params(w: u32, h: u32, step: usize) -> ShapeRenderParams {
    let k = step_k(step) as f64;
    let scale = f64::from(w) / 6000.0;
    let rx_out = (f64::from(w) * 0.28).max(16.0);
    let ry_out = (f64::from(h) * 0.28).max(12.0);
    let cx = rx_out * 1.1;
    let cy = ry_out * 1.1;

    let build_ring = |count: usize, rx: f64, ry: f64, phase: f64, wobble: f64| -> VectorSubpath {
        let mut nodes = Vec::with_capacity(count);
        let step_rad = std::f64::consts::TAU / (count as f64);
        let h_len = 0.26 * step_rad;
        for idx in 0..count {
            let a = phase + (idx as f64) * step_rad;
            let rad_mod = 1.0 + wobble * if idx % 2 == 0 { 1.0 } else { -0.7 };
            let px = cx + rx * rad_mod * kura_engine::math::cos(a);
            let py = cy + ry * rad_mod * kura_engine::math::sin(a);
            let tx = -rx * rad_mod * kura_engine::math::sin(a) * h_len;
            let ty = ry * rad_mod * kura_engine::math::cos(a) * h_len;
            nodes.push(BezierNode {
                anchor: [px, py],
                handle_in: Some([-tx, -ty]),
                handle_out: Some([tx, ty]),
            });
        }
        VectorSubpath {
            closed: true,
            nodes,
        }
    };

    let outer = build_ring(10, rx_out, ry_out, k * 0.02, 0.14 + k * 0.0015);
    let inner = build_ring(6, rx_out * 0.46, ry_out * 0.46, -k * 0.025, 0.10);
    let dash_unit = (24.0 * scale).clamp(3.0, 32.0);
    let stroke_w = (12.0 * scale).clamp(2.0, 24.0);
    let r0 = (60.0 + k * 2.2).clamp(40.0, 255.0) as u8;
    let g1 = (220.0 - k * 1.8).clamp(40.0, 255.0) as u8;
    ShapeRenderParams {
        shape: ShapeKind::Path {
            path: VectorPath {
                subpaths: vec![outer, inner],
                fill_rule: VectorFillRule::EvenOdd,
            },
        },
        fill: VectorFill::RadialGradient {
            center: [0.45, 0.45],
            edge: [1.0, 0.5],
            stops: vec![
                GradientStop {
                    offset: 0.0,
                    color: [r0, 196, 244, 240],
                },
                GradientStop {
                    offset: 1.0,
                    color: [164, g1, 92, 240],
                },
            ],
        },
        stroke: Some(VectorStroke {
            color: [255, 248, 224, 255],
            width: stroke_w,
            align: StrokeAlign::Center,
            cap: StrokeCap::Round,
            join: StrokeJoin::Round,
            miter_limit: 4.0,
            dash: vec![dash_unit * 2.0, dash_unit, dash_unit * 0.75, dash_unit],
            dash_offset: k * (3.5 * scale).max(0.5),
        }),
        scale_level: 0,
    }
}

/// ケース 6：レイヤー効果 4 種同時（境界線＋ドロップシャドウ＋外側光彩＋内側光彩）。
fn effects_all4_params(w: u32, step: usize) -> LayerEffectsParams {
    let k = step_k(step);
    let small = w < 1000;
    let stroke_w = if small {
        (2 + (k % 6)) as u16
    } else {
        (12 + (k % 20)) as u16
    };
    let shadow_dx = if small {
        2 + (k % 5) as i32
    } else {
        24 + (k as i32 % 32)
    };
    let shadow_dy = if small {
        2 + ((k + 2) % 5) as i32
    } else {
        28 + ((k as i32 * 2) % 36)
    };
    let shadow_blur = if small {
        (2 + (k % 4)) as u16
    } else {
        (32 + (k % 28)) as u16
    };
    let glow_blur = if small {
        (2 + ((k + 1) % 4)) as u16
    } else {
        (28 + (k % 24)) as u16
    };
    let inner_blur = if small {
        (1 + (k % 3)) as u16
    } else {
        (20 + (k % 18)) as u16
    };
    let c_r = (255usize.saturating_sub(k * 2)).clamp(60, 255) as u8;
    let c_g = (110 + k * 2).clamp(60, 255) as u8;
    LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Outside,
            width: stroke_w,
            color: [c_r, 240, 224, 255],
            opacity: 95,
        }),
        drop_shadow: Some(DropShadowEffect {
            enabled: true,
            offset_x: shadow_dx,
            offset_y: shadow_dy,
            blur: shadow_blur,
            spread: if small { 1 } else { 8 },
            color: [10, 14, 24, 255],
            opacity: 78,
        }),
        outer_glow: Some(OuterGlowEffect {
            enabled: true,
            blur: glow_blur,
            spread: if small { 1 } else { 6 },
            color: [72, c_g, 255, 255],
            opacity: 72,
        }),
        inner_glow: Some(InnerGlowEffect {
            enabled: true,
            blur: inner_blur,
            choke: if small { 1 } else { 4 },
            color: [255, 232, 128, 255],
            opacity: 76,
        }),
        preview_pad: None,
    }
}

/// ケース 7 用：文字＋効果連結ブランチの固定効果パラメータ。
fn chain_text_effects_params(w: u32) -> LayerEffectsParams {
    let small = w < 1000;
    LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Outside,
            width: if small { 2 } else { 10 },
            color: [22, 26, 40, 255],
            opacity: 100,
        }),
        drop_shadow: Some(DropShadowEffect {
            enabled: true,
            offset_x: if small { 2 } else { 20 },
            offset_y: if small { 2 } else { 24 },
            blur: if small { 2 } else { 24 },
            spread: if small { 0 } else { 4 },
            color: [8, 10, 18, 255],
            opacity: 75,
        }),
        outer_glow: Some(OuterGlowEffect {
            enabled: true,
            blur: if small { 2 } else { 18 },
            spread: if small { 0 } else { 3 },
            color: [96, 200, 255, 255],
            opacity: 65,
        }),
        inner_glow: None,
        preview_pad: None,
    }
}

struct TextShapesCase {
    case: &'static str,
    item: &'static str,
    note: &'static str,
    graph: Graph,
    focus: NodeId,
    /// 追加の固定入力（`InputId(1)..`）。
    extra_inputs: Vec<(InputId, Digest, Value)>,
    edit: EditFn,
    expect_max_misses: Option<usize>,
}

fn build_cases(w: u32, h: u32) -> Result<Vec<TextShapesCase>, String> {
    let font_std = generate_font_value(FontPreset::Standard).map_err(|e| e.to_string())?;
    let font_fb = generate_font_value(FontPreset::FallbackExtra).map_err(|e| e.to_string())?;
    let std_hash = Digest([0x51; 32]);
    let fb_hash = Digest([0x52; 32]);
    let fixed_img_hash = Digest([0x53; 32]);
    let fixed_w = (w / 4).max(16);
    let fixed_h = (h / 4).max(16);
    let fixed_img = InputGen::Noise {
        w: fixed_w,
        h: fixed_h,
        fmt: PixelFormat::Rgba8,
        seed: 2510,
    }
    .generate()
    .map_err(|e| e.to_string())?;

    let mut cases = Vec::with_capacity(7);

    // ── 1. photo-text-box-horiz-40ch ──
    {
        let mut g = Graph::new_single();
        g.inputs.push(InputSlot {
            id: InputId(1),
            role: InputRole::Fixed { hash: std_hash },
            decode: Default::default(),
        });
        let anchor = IPoint {
            x: i64::from(w / 10),
            y: i64::from(h / 8),
        };
        let init_p = horiz_40ch_params(w, 0);
        let (ox, oy) = text_origin(&init_p, &[font_ref(&font_std)?])?;
        let text_node = push_node(
            &mut g,
            "text.render",
            1,
            serde_json::to_value(&init_p).map_err(|e| e.to_string())?,
            vec![PortRef::Input { id: InputId(1) }],
            1,
            Some(LayerRole::Text),
        );
        let blend = push_node(
            &mut g,
            "layer.blend",
            2,
            json!({
                "mode": "normal",
                "opacity": 1.0,
                "offset": { "x": anchor.x + ox, "y": anchor.y + oy },
                "composite": "over"
            }),
            vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: text_node },
            ],
            2,
            None,
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        let mut edits = Vec::with_capacity(SWEEP_CYCLE);
        for s in 1..=SWEEP_CYCLE {
            let p = horiz_40ch_params(w, s);
            let (ox, oy) = text_origin(&p, &[font_ref(&font_std)?])?;
            edits.push(make_sync_edit(
                text_node,
                serde_json::to_value(&p).map_err(|e| e.to_string())?,
                blend,
                IPoint {
                    x: anchor.x + ox,
                    y: anchor.y + oy,
                },
            )?);
        }
        cases.push(TextShapesCase {
            case: "photo-text-box-horiz-40ch",
            item: "24MP 横書き 40 文字ボックス折り返し（グラデ＋縁取り）",
            note: "日英混在 40 文字ボックス・線形グラデ＋外側縁取り・SetMultiParams 同期",
            graph: g,
            focus: text_node,
            extra_inputs: vec![(InputId(1), std_hash, font_std.clone())],
            edit: precomputed_edit(edits),
            expect_max_misses: Some(2),
        });
    }

    // ── 2. photo-text-vertical ──
    {
        let mut g = Graph::new_single();
        g.inputs.push(InputSlot {
            id: InputId(1),
            role: InputRole::Fixed { hash: std_hash },
            decode: Default::default(),
        });
        let anchor = IPoint {
            x: i64::from(w * 2 / 3),
            y: i64::from(h / 10),
        };
        let init_p = vert_mixed_params(h, 0);
        let (ox, oy) = text_origin(&init_p, &[font_ref(&font_std)?])?;
        let text_node = push_node(
            &mut g,
            "text.render",
            1,
            serde_json::to_value(&init_p).map_err(|e| e.to_string())?,
            vec![PortRef::Input { id: InputId(1) }],
            11,
            Some(LayerRole::Text),
        );
        let blend = push_node(
            &mut g,
            "layer.blend",
            2,
            json!({
                "mode": "normal",
                "opacity": 1.0,
                "offset": { "x": anchor.x + ox, "y": anchor.y + oy },
                "composite": "over"
            }),
            vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: text_node },
            ],
            12,
            None,
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        let mut edits = Vec::with_capacity(SWEEP_CYCLE);
        for s in 1..=SWEEP_CYCLE {
            let p = vert_mixed_params(h, s);
            let (ox, oy) = text_origin(&p, &[font_ref(&font_std)?])?;
            edits.push(make_sync_edit(
                text_node,
                serde_json::to_value(&p).map_err(|e| e.to_string())?,
                blend,
                IPoint {
                    x: anchor.x + ox,
                    y: anchor.y + oy,
                },
            )?);
        }
        cases.push(TextShapesCase {
            case: "photo-text-vertical",
            item: "24MP 縦書き文字（vrt2/vert・日英混在）",
            note: "縦書き約物置換・傍線・縁取り・SetMultiParams 同期",
            graph: g,
            focus: text_node,
            extra_inputs: vec![(InputId(1), std_hash, font_std.clone())],
            edit: precomputed_edit(edits),
            expect_max_misses: Some(2),
        });
    }

    // ── 3. photo-text-layers10-top ──
    {
        let mut g = Graph::new_single();
        g.inputs.push(InputSlot {
            id: InputId(1),
            role: InputRole::Fixed {
                hash: fixed_img_hash,
            },
            decode: Default::default(),
        });
        g.inputs.push(InputSlot {
            id: InputId(2),
            role: InputRole::Fixed { hash: std_hash },
            decode: Default::default(),
        });
        g.inputs.push(InputSlot {
            id: InputId(3),
            role: InputRole::Fixed { hash: fb_hash },
            decode: Default::default(),
        });
        let mut spine = PortRef::Input { id: InputId(0) };
        for i in 0..8 {
            let ox = ((i64::from(w) / 12) * (i as i64 + 1)).min(i64::from(w).saturating_sub(8));
            let oy =
                ((i64::from(h) / 14) * ((i % 5) as i64 + 1)).min(i64::from(h).saturating_sub(8));
            let b = push_node(
                &mut g,
                "layer.blend",
                2,
                json!({
                    "mode": if i % 3 == 0 { "multiply" } else if i % 3 == 1 { "screen" } else { "normal" },
                    "opacity": 0.72,
                    "offset": { "x": ox, "y": oy },
                    "composite": "over"
                }),
                vec![spine, PortRef::Input { id: InputId(1) }],
                20 + i as u64,
                None,
            );
            spine = PortRef::Node { id: b };
        }
        let anchor = IPoint {
            x: i64::from(w / 6),
            y: i64::from(h / 5),
        };
        let fonts = [font_ref(&font_std)?, font_ref(&font_fb)?];
        let init_p = layers10_text_params(w, 0);
        let (ox, oy) = text_origin(&init_p, &fonts)?;
        let top_text = push_node(
            &mut g,
            "text.render",
            1,
            serde_json::to_value(&init_p).map_err(|e| e.to_string())?,
            vec![
                PortRef::Input { id: InputId(2) },
                PortRef::Input { id: InputId(3) },
            ],
            30,
            Some(LayerRole::Text),
        );
        let top_blend = push_node(
            &mut g,
            "layer.blend",
            2,
            json!({
                "mode": "normal",
                "opacity": 1.0,
                "offset": { "x": anchor.x + ox, "y": anchor.y + oy },
                "composite": "over"
            }),
            vec![spine, PortRef::Node { id: top_text }],
            31,
            None,
        );
        g.outputs[0].from = PortRef::Node { id: top_blend };
        let mut edits = Vec::with_capacity(SWEEP_CYCLE);
        for s in 1..=SWEEP_CYCLE {
            let p = layers10_text_params(w, s);
            let (ox, oy) = text_origin(&p, &fonts)?;
            edits.push(make_sync_edit(
                top_text,
                serde_json::to_value(&p).map_err(|e| e.to_string())?,
                top_blend,
                IPoint {
                    x: anchor.x + ox,
                    y: anchor.y + oy,
                },
            )?);
        }
        cases.push(TextShapesCase {
            case: "photo-text-layers10-top",
            item: "24MP 10 層最上段文字（主＋補助フォント）",
            note: "背景＋固定素材 8 層ピン保持・最上段文字 SetMultiParams（misses <= 2）",
            graph: g,
            focus: top_text,
            extra_inputs: vec![
                (InputId(1), fixed_img_hash, fixed_img),
                (InputId(2), std_hash, font_std.clone()),
                (InputId(3), fb_hash, font_fb),
            ],
            edit: precomputed_edit(edits),
            expect_max_misses: Some(2),
        });
    }

    // ── 4. photo-shape-grad-outside ──
    {
        let mut g = Graph::new_single();
        let anchor = IPoint {
            x: i64::from(w / 10),
            y: i64::from(h / 10),
        };
        let init_p = shape_grad_outside_params(w, h, 0);
        let (ox, oy) = shape_origin(&init_p)?;
        let shape_node = push_node(
            &mut g,
            "shape.render",
            1,
            serde_json::to_value(&init_p).map_err(|e| e.to_string())?,
            vec![],
            41,
            Some(LayerRole::Shape),
        );
        let blend = push_node(
            &mut g,
            "layer.blend",
            2,
            json!({
                "mode": "normal",
                "opacity": 1.0,
                "offset": { "x": anchor.x + ox, "y": anchor.y + oy },
                "composite": "over"
            }),
            vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: shape_node },
            ],
            42,
            None,
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        let mut edits = Vec::with_capacity(SWEEP_CYCLE);
        for s in 1..=SWEEP_CYCLE {
            let p = shape_grad_outside_params(w, h, s);
            let (ox, oy) = shape_origin(&p)?;
            edits.push(make_sync_edit(
                shape_node,
                serde_json::to_value(&p).map_err(|e| e.to_string())?,
                blend,
                IPoint {
                    x: anchor.x + ox,
                    y: anchor.y + oy,
                },
            )?);
        }
        cases.push(TextShapesCase {
            case: "photo-shape-grad-outside",
            item: "24MP 大判角丸図形（グラデ塗り＋outside ストローク）",
            note: "RoundedRect・3 点線形グラデ＋outside Clear/Plus・SetMultiParams 同期",
            graph: g,
            focus: shape_node,
            extra_inputs: Vec::new(),
            edit: precomputed_edit(edits),
            expect_max_misses: Some(2),
        });
    }

    // ── 5. photo-shape-bezier16-dash ──
    {
        let mut g = Graph::new_single();
        let anchor = IPoint {
            x: i64::from(w / 10),
            y: i64::from(h / 10),
        };
        let init_p = shape_bezier16_dash_params(w, h, 0);
        let (ox, oy) = shape_origin(&init_p)?;
        let shape_node = push_node(
            &mut g,
            "shape.render",
            1,
            serde_json::to_value(&init_p).map_err(|e| e.to_string())?,
            vec![],
            51,
            Some(LayerRole::Shape),
        );
        let blend = push_node(
            &mut g,
            "layer.blend",
            2,
            json!({
                "mode": "normal",
                "opacity": 1.0,
                "offset": { "x": anchor.x + ox, "y": anchor.y + oy },
                "composite": "over"
            }),
            vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: shape_node },
            ],
            52,
            None,
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        let mut edits = Vec::with_capacity(SWEEP_CYCLE);
        for s in 1..=SWEEP_CYCLE {
            let p = shape_bezier16_dash_params(w, h, s);
            let (ox, oy) = shape_origin(&p)?;
            edits.push(make_sync_edit(
                shape_node,
                serde_json::to_value(&p).map_err(|e| e.to_string())?,
                blend,
                IPoint {
                    x: anchor.x + ox,
                    y: anchor.y + oy,
                },
            )?);
        }
        cases.push(TextShapesCase {
            case: "photo-shape-bezier16-dash",
            item: "24MP 16 頂点 3 次ベジェ複合パス（evenOdd＋破線）",
            note: "2 閉サブパス 16 頂点・evenOdd・円形グラデ＋破線・SetMultiParams 同期",
            graph: g,
            focus: shape_node,
            extra_inputs: Vec::new(),
            edit: precomputed_edit(edits),
            expect_max_misses: Some(2),
        });
    }

    // ── 6. photo-effects-all4-sync ──
    {
        let mut g = Graph::new_single();
        let anchor = IPoint {
            x: i64::from(w / 4),
            y: i64::from(h / 4),
        };
        let scale = f64::from(w) / 6000.0;
        let shape_p = ShapeRenderParams {
            shape: ShapeKind::RoundedRect {
                width: (1600.0 * scale).clamp(24.0, 2000.0),
                height: (800.0 * scale).clamp(18.0, 1200.0),
                radius: (100.0 * scale).clamp(4.0, 140.0),
            },
            fill: VectorFill::Solid {
                color: [56, 132, 232, 255],
            },
            stroke: None,
            scale_level: 0,
        };
        let (sox, soy) = shape_origin(&shape_p)?;
        let shape_node = push_node(
            &mut g,
            "shape.render",
            1,
            serde_json::to_value(&shape_p).map_err(|e| e.to_string())?,
            vec![],
            61,
            Some(LayerRole::Shape),
        );
        let init_fx = effects_all4_params(w, 0);
        let [pl, pt, _, _] = effects_pad(&init_fx);
        let fx_node = push_node(
            &mut g,
            "layer.effects",
            1,
            serde_json::to_value(&init_fx).map_err(|e| e.to_string())?,
            vec![PortRef::Node { id: shape_node }],
            62,
            None,
        );
        let blend = push_node(
            &mut g,
            "layer.blend",
            2,
            json!({
                "mode": "normal",
                "opacity": 1.0,
                "offset": {
                    "x": anchor.x + sox - i64::from(pl),
                    "y": anchor.y + soy - i64::from(pt)
                },
                "composite": "over"
            }),
            vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: fx_node },
            ],
            63,
            None,
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        let mut edits = Vec::with_capacity(SWEEP_CYCLE);
        for s in 1..=SWEEP_CYCLE {
            let fx = effects_all4_params(w, s);
            let [pl, pt, _, _] = effects_pad(&fx);
            edits.push(make_sync_edit(
                fx_node,
                serde_json::to_value(&fx).map_err(|e| e.to_string())?,
                blend,
                IPoint {
                    x: anchor.x + sox - i64::from(pl),
                    y: anchor.y + soy - i64::from(pt),
                },
            )?);
        }
        cases.push(TextShapesCase {
            case: "photo-effects-all4-sync",
            item: "24MP レイヤー効果 4 種同時（effects_pad 同期）",
            note: "境界線＋影＋外側／内側光彩 4 種同時・SetMultiParams 0 ドリフト同期（misses <= 2）",
            graph: g,
            focus: fx_node,
            extra_inputs: Vec::new(),
            edit: precomputed_edit(edits),
            expect_max_misses: Some(2),
        });
    }

    // ── 7. photo-text-shape-effects-chain ──
    {
        let mut g = Graph::new_single();
        g.inputs.push(InputSlot {
            id: InputId(1),
            role: InputRole::Fixed { hash: std_hash },
            decode: Default::default(),
        });
        let scale = f64::from(w) / 6000.0;
        // 下層：図形＋効果（キャッシュに残り続ける）
        let lower_shape = push_node(
            &mut g,
            "shape.render",
            1,
            serde_json::to_value(&ShapeRenderParams {
                shape: ShapeKind::Star {
                    width: (1200.0 * scale).clamp(24.0, 1600.0),
                    height: (1200.0 * scale).clamp(24.0, 1600.0),
                    points: 5,
                    inner_ratio: 0.45,
                    rotation_deg: 12.0,
                },
                fill: VectorFill::Solid {
                    color: [236, 176, 52, 232],
                },
                stroke: None,
                scale_level: 0,
            })
            .map_err(|e| e.to_string())?,
            vec![],
            71,
            Some(LayerRole::Shape),
        );
        let lower_fx_p = chain_text_effects_params(w);
        let [lpl, lpt, _, _] = effects_pad(&lower_fx_p);
        let lower_fx = push_node(
            &mut g,
            "layer.effects",
            1,
            serde_json::to_value(&lower_fx_p).map_err(|e| e.to_string())?,
            vec![PortRef::Node { id: lower_shape }],
            72,
            None,
        );
        let lower_blend = push_node(
            &mut g,
            "layer.blend",
            2,
            json!({
                "mode": "normal",
                "opacity": 0.9,
                "offset": {
                    "x": i64::from(w / 2) - i64::from(lpl),
                    "y": i64::from(h / 2) - i64::from(lpt)
                },
                "composite": "over"
            }),
            vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: lower_fx },
            ],
            73,
            None,
        );

        // 最上層：文字 → layer.effects → layer.blend（文字編集 1 操作で効果まで連結再描画）
        let top_anchor = IPoint {
            x: i64::from(w / 8),
            y: i64::from(h / 6),
        };
        let top_fx_p = chain_text_effects_params(w);
        let [tpl, tpt, _, _] = effects_pad(&top_fx_p);
        let init_t = horiz_40ch_params(w, 0);
        let (tox, toy) = text_origin(&init_t, &[font_ref(&font_std)?])?;
        let top_text = push_node(
            &mut g,
            "text.render",
            1,
            serde_json::to_value(&init_t).map_err(|e| e.to_string())?,
            vec![PortRef::Input { id: InputId(1) }],
            74,
            Some(LayerRole::Text),
        );
        let top_fx = push_node(
            &mut g,
            "layer.effects",
            1,
            serde_json::to_value(&top_fx_p).map_err(|e| e.to_string())?,
            vec![PortRef::Node { id: top_text }],
            75,
            None,
        );
        let top_blend = push_node(
            &mut g,
            "layer.blend",
            2,
            json!({
                "mode": "normal",
                "opacity": 1.0,
                "offset": {
                    "x": top_anchor.x + tox - i64::from(tpl),
                    "y": top_anchor.y + toy - i64::from(tpt)
                },
                "composite": "over"
            }),
            vec![
                PortRef::Node { id: lower_blend },
                PortRef::Node { id: top_fx },
            ],
            76,
            None,
        );
        g.outputs[0].from = PortRef::Node { id: top_blend };

        let mut edits = Vec::with_capacity(SWEEP_CYCLE);
        for s in 1..=SWEEP_CYCLE {
            let p = horiz_40ch_params(w, s);
            let (tox, toy) = text_origin(&p, &[font_ref(&font_std)?])?;
            edits.push(make_sync_edit(
                top_text,
                serde_json::to_value(&p).map_err(|e| e.to_string())?,
                top_blend,
                IPoint {
                    x: top_anchor.x + tox - i64::from(tpl),
                    y: top_anchor.y + toy - i64::from(tpt),
                },
            )?);
        }
        cases.push(TextShapesCase {
            case: "photo-text-shape-effects-chain",
            item: "24MP 文字＋レイヤー効果連結ブランチ（下層図形＋効果保持）",
            note: "下層図形＋効果をキャッシュ保持し、文字→効果→合成の 3 ノード連結編集（misses <= 3）",
            graph: g,
            focus: top_text,
            extra_inputs: vec![(InputId(1), std_hash, font_std)],
            edit: precomputed_edit(edits),
            expect_max_misses: Some(3),
        });
    }

    Ok(cases)
}

fn open_editor_for_case<'r>(
    rt: &'r kura_core::edit::EngineRuntime,
    photo_val: &Value,
    source: Digest,
    tc: &TextShapesCase,
) -> Result<Editor<'r>, EngineError> {
    let mut inputs = BTreeMap::new();
    inputs.insert(
        InputId(0),
        FingerprintedInput::new(photo_val.clone(), source)?,
    );
    for (id, hash, val) in &tc.extra_inputs {
        inputs.insert(*id, FingerprintedInput::new(val.clone(), *hash)?);
    }
    Editor::open_multi(rt, &tc.graph, inputs, tc.focus, PHOTO_LEVEL)
}

/// M25 文字・図形・レイヤー効果のベンチ（NFR-11・NFR-16）。
pub(super) fn bench(ctx: &mut Ctx, check: bool) -> Result<(), String> {
    let timed = ctx.wants(11);
    let photo = ctx.photo()?.clone();
    let photo_note = if ctx.opts.quick {
        format!("{}（--quick）", photo.label)
    } else {
        photo.label.clone()
    };
    let (w, h) = match &photo.value {
        Value::Image(im) => (im.px.width(), im.px.height()),
        _ => return Err("写真が画像ではありません".into()),
    };
    let source = Digest([0x25; 32]);
    let cases = build_cases(w, h)?;
    let threads_list = if timed {
        ctx.preview_set()
    } else {
        vec![ctx.opts.preview_threads]
    };

    for threads in threads_list {
        let rt = ctx.runtime(threads)?;
        let judged = threads == ctx.opts.preview_threads;
        for tc in &cases {
            let level = PHOTO_LEVEL;
            let item = format!("{}（レベル {level}）", tc.item);
            let case_name = format!("{}{}", tc.case, photo.suffix);
            let mut editor =
                open_editor_for_case(&rt, &photo.value, source, tc).map_err(at(tc.case))?;
            let load = load1();
            let (warmup, n) = if timed {
                (ctx.sizes.edit_warmup, ctx.sizes.edit_n)
            } else {
                (0, 1)
            };
            let c = clock();
            let mut levels = Vec::new();
            let mut max_misses = 0u64;
            let mut last_changed_tiles = 0usize;

            let stats = measure(&c, warmup, n, |i| {
                let edit = (tc.edit)(i);
                let r = editor.step(Step::Preview(edit), level)?;
                levels.push(r.level);
                if i >= warmup {
                    max_misses = max_misses.max(r.rendered.stats.misses);
                    last_changed_tiles = match &r.rendered.changed {
                        OutputChange::All => usize::MAX,
                        OutputChange::Tiles(map) => map.values().map(|t| t.count()).sum(),
                        OutputChange::Samples(_) => 0,
                    };
                }
                Ok(r)
            })
            .map_err(at(tc.case))?;

            let fallback = levels.iter().any(|l| *l != level);
            if !fallback
                && let Some(limit) = tc.expect_max_misses
                && max_misses > limit as u64
            {
                return Err(format!(
                    "{}: キャッシュミス回数が期待上限を超えました (max_misses={max_misses} > {limit})",
                    tc.case
                ));
            }

            if timed {
                let mut rec = Record::timed(
                    ctx.run, 11, "preview", &case_name, &item, threads, stats, judged, load,
                )
                .with_note(tc.note)
                .with_note(&photo_note);
                rec.stage = levels.last().copied();
                if fallback {
                    rec = rec.with_note(PHOTO_FALLBACK).into_reference();
                }
                rec.extra = json!({
                    "level": if fallback { 0 } else { level },
                    "max_misses": max_misses,
                    "changed_tiles": last_changed_tiles,
                    "cache_mib": editor.ed.cache().bytes() as f64 / MIB,
                    "pinned_mib": editor.ed.cache().pinned_bytes() as f64 / MIB,
                });
                ctx.push(rec);
            }

            if check && judged {
                check_paths(ctx, &mut editor, &case_name, &item, threads)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use kura_engine::NoMonitor;
    use kura_engine::render::Engine;

    use super::super::{run, runtime};
    use super::*;

    /// M25 段 7：全 7 ケースの空振り 0 件（初期出力・全スイープ出力がすべて一意）・
    /// 縮小レベル 2 適用（フォールバック 0）・下層キャッシュピン保持（`misses <= 上限`）・
    /// エディタ等倍⇔一括 1T 1 ビット一致を常時検証する。
    #[test]
    fn text_shapes_bench_cases_are_unique_and_hit_fast_paths() {
        assert_eq!(HORIZ_40CH.chars().count(), 40);
        let w = 240u32;
        let h = 160u32;
        let photo = InputGen::Photo { w, h, seed: 2500 }.generate().unwrap();
        let source = Digest([0x25; 32]);
        let rt = runtime(2, 2, Some(256 << 20)).unwrap();
        let cases = build_cases(w, h).unwrap();
        assert_eq!(cases.len(), 7);

        let hash_view = |pv: &kura_engine::render::region::PartialValue| -> [u8; 32] {
            let rect = pv.frame_rect(0).unwrap();
            let mut h = blake3::Hasher::new();
            h.update(&rect.w.to_le_bytes());
            h.update(&rect.h.to_le_bytes());
            let valid = pv.valid(0).unwrap();
            for (tx, ty) in valid.iter() {
                h.update(&tx.to_le_bytes());
                h.update(&ty.to_le_bytes());
                h.update(pv.tile(0, tx, ty).unwrap());
            }
            *h.finalize().as_bytes()
        };

        let sweep_steps = 12usize;
        for tc in &cases {
            let mut editor = open_editor_for_case(&rt, &photo, source, tc).unwrap();
            let init_view = editor.render(PHOTO_LEVEL).unwrap();
            let mut seen = BTreeSet::new();
            seen.insert(hash_view(init_view.rendered.view.value()));

            for i in 0..sweep_steps {
                let edit = (tc.edit)(i);
                let r = editor.step(Step::Preview(edit), PHOTO_LEVEL).unwrap();
                assert_eq!(
                    r.level, PHOTO_LEVEL,
                    "{}: レベル {PHOTO_LEVEL} がフォールバックしました (level={})",
                    tc.case, r.level
                );
                if let Some(limit) = tc.expect_max_misses {
                    assert!(
                        r.rendered.stats.misses <= limit as u64,
                        "{}: misses={} > {limit} (step={i})",
                        tc.case,
                        r.rendered.stats.misses
                    );
                }
                let view_hash = hash_view(r.rendered.view.value());
                assert!(
                    seen.insert(view_hash),
                    "{}: step={i} が初期値または既存ステップと同一画素（空振り）です",
                    tc.case
                );
            }

            // 最終文書の一括 1T ⇔ エディタ等倍 1 ビット一致
            let ed_full = rt
                .preview(|e| editor.ed.render(e, true, &NoMonitor))
                .unwrap();
            let doc_json = editor.ed.document().unwrap();
            let fresh = Engine::new().unwrap();
            let bulk = kura_test_support::testing::bench::path::bulk_render(
                &fresh,
                &doc_json,
                &kura_test_support::testing::bench::path::plain_inputs(editor.ed.inputs()),
                &NoMonitor,
            )
            .unwrap();
            assert_eq!(
                ed_full.outputs[0].digest,
                Some(bulk.outputs[0].digest),
                "{}: エディタ等倍とキャッシュなし一括が不一致です",
                tc.case
            );
        }
    }

    /// `--quick --only 11,16 --group text_shapes` が debug でも通り、全 7 ケースの NFR-11・NFR-16 が記録される。
    #[test]
    fn quick_m25_text_shapes_bench_runs() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("m25.json");
        let args: Vec<String> = [
            "--quick",
            "--only",
            "11,16",
            "--group",
            "text_shapes",
            "--json",
            &out.display().to_string(),
        ]
        .into_iter()
        .map(String::from)
        .collect();
        run(&args).unwrap();
        let j: J = serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
        let records = j["records"].as_array().unwrap();
        for case in [
            "photo-text-box-horiz-40ch",
            "photo-text-vertical",
            "photo-text-layers10-top",
            "photo-shape-grad-outside",
            "photo-shape-bezier16-dash",
            "photo-effects-all4-sync",
            "photo-text-shape-effects-chain",
        ] {
            assert!(
                records.iter().any(|r| r["nfr"] == 11 && r["case"] == case),
                "NFR-11 の記録 {case} がありません"
            );
            assert!(
                records.iter().any(|r| r["nfr"] == 16 && r["case"] == case),
                "NFR-16 の記録 {case} がありません"
            );
        }
    }
}
