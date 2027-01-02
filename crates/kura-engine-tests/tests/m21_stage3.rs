//! M21 段 3 受け入れテスト（docs/editing.md §21.4・§17 E71）：
//! - メインチェーン単位 `BackboneUnit` による `AddNode`/`RemoveNode`/`MoveNode` の一般化（マスク付き調整・`mask.fill`・`mask.erase`・独立レイヤーブランチ）
//! - 非単位の共有分岐点（複数レイヤー共有・古いメインチェーンポート跨ぎ・`outputs[1]`・孤立ノード参照）に対する無汚染 `BadGraph` 拒否
//! - `doc::compose_at` の分岐・マスク付き文書への途中挿入一般化（線形・DAG レシピ、`KeepBase`・`FollowRecipe`）
//! - `Recipe::from_doc` の未到達孤立ノード自動剪定（0 入力 `image.blank`・外された合流ブランチ・未使用 `Fixed` 入力）と残存 0 入力拒否
//! - `recipe/bind.rs`（`Engine::instantiate`・`Engine::instantiate_at`）の DAG 並べ替え・途中挿入後の `NodeId` 結び付けと E4 一致

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;

use kura_engine::doc::{
    self, ComposeOutput, DecodeOptions, FormatChoice, Graph, InputId, InputRole, InputSlot, Node,
    NodeId, OutputId, OutputSpec, PortRef,
};
use kura_engine::geom::IPoint;
use kura_engine::ops::mask::paint::{MaskPaintAction, MaskPaintMode};
use kura_engine::ops::util::GridParam;
use kura_engine::paint::{Brush, BrushShape, PointList};
use kura_engine::recipe::{
    BindError, Binding, Facts, PivotFact, Recipe, RecipeKind, SettingKey, Source,
};
use kura_engine::render::cache::{FingerprintedInput, NodeCache, RenderOptions};
use kura_engine::render::{Engine, InputValue};
use kura_engine::session::{
    CommitMode, Edit, EditSession, HistoryLimits, SubgraphNode, SubgraphPort, SubgraphSplice,
};
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster};
use kura_engine::{Digest, EngineError, IssueCode, Issues, NoMonitor, Value};
use serde_json::json;

fn engine() -> Engine {
    Engine::new().unwrap()
}

fn make_image(w: u32, h: u32, fmt: PixelFormat, seed: u8) -> Value {
    let px = Raster::from_tile_fn(w, h, fmt, None, &NoMonitor, |r, out| {
        let bpp = fmt.bytes_per_pixel();
        for dy in 0..r.h {
            let y = (r.y + i64::from(dy)) as u32;
            for dx in 0..r.w {
                let x = (r.x + i64::from(dx)) as u32;
                let off = (dy * r.w + dx) as usize * bpp;
                let patch = (8..28).contains(&x) && (6..26).contains(&y);
                let rv = if patch {
                    220u8.wrapping_add(seed)
                } else {
                    ((x * 180 / w.max(1)) as u8).wrapping_add(seed)
                };
                let gv = if patch {
                    50u8.wrapping_add(seed)
                } else {
                    ((y * 200 / h.max(1)) as u8).wrapping_add(seed.wrapping_mul(3))
                };
                let bv = if patch {
                    40u8
                } else {
                    (((x + y) * 160 / (w + h).max(1)) as u8).wrapping_add(seed)
                };
                match fmt {
                    PixelFormat::Rgb8 => {
                        out[off] = rv;
                        out[off + 1] = gv;
                        out[off + 2] = bv;
                    }
                    PixelFormat::Rgba8 => {
                        out[off] = rv;
                        out[off + 1] = gv;
                        out[off + 2] = bv;
                        out[off + 3] = 255;
                    }
                    PixelFormat::Gray8 => {
                        out[off] = rv;
                    }
                    _ => unreachable!("unused format"),
                }
            }
        }
        Ok(())
    })
    .unwrap();
    Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta::default(),
    }))
}

fn invalid_code(e: &EngineError) -> Option<IssueCode> {
    match e {
        EngineError::Invalid(Issues(issues)) => issues.first().map(|i| i.code),
        _ => None,
    }
}

fn render_digest(engine: &Engine, g: &Graph, vals: &BTreeMap<InputId, InputValue>) -> Digest {
    let shapes = vals.iter().map(|(&id, v)| (id, v.value.shape())).collect();
    let plan = engine.compile(g, &shapes).unwrap();
    engine.render(&plan, vals, &NoMonitor).unwrap().outputs[0].digest
}

fn render_cached_digest(
    engine: &Engine,
    sess: &EditSession,
    fin: &BTreeMap<InputId, FingerprintedInput>,
) -> Digest {
    let shapes = fin.iter().map(|(&id, v)| (id, v.value.shape())).collect();
    let plan = engine.compile_snapshot(sess.head(), &shapes, None).unwrap();
    let mut cache = NodeCache::new(16 << 20);
    engine
        .render_cached(
            &plan,
            fin,
            &mut cache,
            &RenderOptions {
                digests: true,
                focus: None,
                verify_hits: true,
            },
            &NoMonitor,
        )
        .unwrap()
        .outputs[0]
        .digest
        .unwrap()
}

fn node_ids(g: &Graph) -> Vec<NodeId> {
    g.nodes.iter().map(|n| n.id).collect()
}

fn rect_shape_params(x: i64, y: i64, w: i64, h: i64) -> serde_json::Value {
    json!({
        "kind": "rect",
        "rect": { "x": x * 256, "y": y * 256, "w": w * 256, "h": h * 256 },
        "antialias": true,
        "format": "gray8"
    })
}

fn mask_stroke(pts: &[(i64, i64)], size: u8) -> MaskPaintAction {
    MaskPaintAction {
        mode: MaskPaintMode::Add,
        value: 255,
        brush: Brush {
            shape: BrushShape::Square,
            size,
        },
        points: PointList(pts.iter().map(|&(x, y)| IPoint { x, y }).collect()),
    }
}

/// 1 入力のマスク付き調整ダイヤモンドレシピ（`color_range → refine` + `adjust.exposure` → `layer.blend`）。
fn masked_adjust_recipe(ev: f64, output_fmt: FormatChoice) -> Graph {
    let mut g = Graph::new_single();
    g.nodes.push(Node {
        id: NodeId(1),
        op: "adjust.exposure".into(),
        v: 1,
        params: json!({ "ev": ev }),
        inputs: vec![PortRef::Input { id: InputId(0) }],
        seed: 101,
        enabled: true,
        meta: None,
    });
    g.nodes.push(Node {
        id: NodeId(2),
        op: "mask.color_range".into(),
        v: 1,
        params: json!({ "color": [220, 50, 40], "tolerance": 50, "softness": 15 }),
        inputs: vec![PortRef::Input { id: InputId(0) }],
        seed: 102,
        enabled: true,
        meta: None,
    });
    g.nodes.push(Node {
        id: NodeId(3),
        op: "mask.refine".into(),
        v: 1,
        params: json!({ "morph": 1, "feather": 1.0, "invert": false }),
        inputs: vec![PortRef::Node { id: NodeId(2) }],
        seed: 103,
        enabled: true,
        meta: None,
    });
    g.nodes.push(Node {
        id: NodeId(4),
        op: "layer.blend".into(),
        v: 1,
        params: json!({ "mode": "normal", "opacity": 0.85 }),
        inputs: vec![
            PortRef::Input { id: InputId(0) },
            PortRef::Node { id: NodeId(1) },
            PortRef::Node { id: NodeId(3) },
        ],
        seed: 104,
        enabled: true,
        meta: None,
    });
    g.outputs[0].from = PortRef::Node { id: NodeId(4) };
    g.outputs[0].format = output_fmt;
    g.next_id = 5;
    g
}

/// E71-1：`BackboneUnit` による `AddNode`/`RemoveNode`/`MoveNode` の一般化。
/// マスク付き調整ダイヤモンド（複数 `prev` 参照を持つ `mask.combine(mask.shape, mask.color_range)` ブランチ含む）・
/// `mask.fill`（`mask.wand` ブランチ）・`mask.erase`（0 入力 `image.blank → mask.paint` ブランチ）に対して、
/// 全 `entry_ports` の一括張り替え・プライベートブランチ一括回収・`Arc` 共有・1 回の Undo/Redo・描画一致を確認する。
#[test]
fn e71_backbone_unit_add_remove_move_on_masked_diamonds_and_fill_erase() {
    let engine = engine();
    let bg = make_image(48, 40, PixelFormat::Rgba8, 0);
    let plain_in = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: bg.clone(),
            source: Digest([1; 32]),
        },
    )]);
    let fin_in = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(bg.clone(), Digest([1; 32])).unwrap(),
    )]);

    let mut g0 = Graph::new_single();
    let exp = g0
        .push_linear("adjust.exposure", 1, json!({ "ev": 0.25 }), 1)
        .unwrap();
    let mut sess =
        EditSession::open(&engine, &g0, Digest([9; 32]), HistoryLimits::default()).unwrap();

    // 1. マスク付き調整ダイヤモンド D1：
    //    layer.blend(exp, tone(exp), refine(combine(shape(exp), color_range(exp))))
    let d1_blend = sess
        .commit(
            &engine,
            Edit::InsertSubgraph {
                nodes: vec![
                    SubgraphNode {
                        op: "adjust.tone".into(),
                        v: 1,
                        params: json!({ "contrast": 25.0 }),
                        inputs: vec![SubgraphPort::Node { id: exp }],
                        seed: Some(10),
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "mask.shape".into(),
                        v: 1,
                        params: rect_shape_params(4, 4, 24, 24),
                        inputs: vec![SubgraphPort::Node { id: exp }],
                        seed: Some(11),
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "mask.color_range".into(),
                        v: 1,
                        params: json!({ "color": [220, 50, 40], "tolerance": 60, "softness": 10 }),
                        inputs: vec![SubgraphPort::Node { id: exp }],
                        seed: Some(12),
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "mask.combine".into(),
                        v: 1,
                        params: json!({ "mode": "add" }),
                        inputs: vec![
                            SubgraphPort::New { index: 1 },
                            SubgraphPort::New { index: 2 },
                        ],
                        seed: Some(13),
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "mask.refine".into(),
                        v: 1,
                        params: json!({ "morph": 1, "feather": 1.0, "invert": false }),
                        inputs: vec![SubgraphPort::New { index: 3 }],
                        seed: Some(14),
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "layer.blend".into(),
                        v: 1,
                        params: json!({ "mode": "normal", "opacity": 0.9 }),
                        inputs: vec![
                            SubgraphPort::Node { id: exp },
                            SubgraphPort::New { index: 0 },
                            SubgraphPort::New { index: 4 },
                        ],
                        seed: Some(15),
                        enabled: true,
                    },
                ],
                splice: Some(SubgraphSplice::Output {
                    output: OutputId(0),
                    new_index: 5,
                }),
            },
            CommitMode::Step,
        )
        .unwrap()
        .created
        .unwrap();
    let d1_tone = NodeId(d1_blend.0 - 5);
    let d1_shape = NodeId(d1_blend.0 - 4);
    let d1_cr = NodeId(d1_blend.0 - 3);
    let d1_combine = NodeId(d1_blend.0 - 2);
    let d1_refine = NodeId(d1_blend.0 - 1);

    // 2. mask.fill 単位 D2：mask.fill(d1_blend, refine(wand(d1_blend)))
    let d2_fill = sess
        .commit(
            &engine,
            Edit::InsertSubgraph {
                nodes: vec![
                    SubgraphNode {
                        op: "mask.wand".into(),
                        v: 1,
                        params: json!({ "at": { "x": 16, "y": 16 }, "tolerance": 30 }),
                        inputs: vec![SubgraphPort::Node { id: d1_blend }],
                        seed: Some(20),
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "mask.refine".into(),
                        v: 1,
                        params: json!({ "morph": 0, "feather": 1.0, "invert": false }),
                        inputs: vec![SubgraphPort::New { index: 0 }],
                        seed: Some(21),
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "mask.fill".into(),
                        v: 1,
                        params: json!({ "color": [30, 140, 240, 200], "opacity": 0.6, "blend": "over" }),
                        inputs: vec![
                            SubgraphPort::Node { id: d1_blend },
                            SubgraphPort::New { index: 1 },
                        ],
                        seed: Some(22),
                        enabled: true,
                    },
                ],
                splice: Some(SubgraphSplice::Output {
                    output: OutputId(0),
                    new_index: 2,
                }),
            },
            CommitMode::Step,
        )
        .unwrap()
        .created
        .unwrap();
    let d2_wand = NodeId(d2_fill.0 - 2);
    let d2_refine = NodeId(d2_fill.0 - 1);

    // 3. mask.erase 単位 D3（0 入力 image.blank → mask.paint ブランチ）
    let d3_erase = sess
        .commit(
            &engine,
            Edit::InsertSubgraph {
                nodes: vec![
                    SubgraphNode {
                        op: "image.blank".into(),
                        v: 1,
                        params: json!({ "width": 48, "height": 40, "format": "gray8", "color": [0, 0, 0, 255] }),
                        inputs: Vec::new(),
                        seed: Some(30),
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "mask.paint".into(),
                        v: 1,
                        params: json!({ "actions": [mask_stroke(&[(2, 2), (10, 10)], 4)] }),
                        inputs: vec![SubgraphPort::New { index: 0 }],
                        seed: Some(31),
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "mask.erase".into(),
                        v: 1,
                        params: json!({ "opacity": 0.75 }),
                        inputs: vec![
                            SubgraphPort::Node { id: d2_fill },
                            SubgraphPort::New { index: 1 },
                        ],
                        seed: Some(32),
                        enabled: true,
                    },
                ],
                splice: Some(SubgraphSplice::Output {
                    output: OutputId(0),
                    new_index: 2,
                }),
            },
            CommitMode::Step,
        )
        .unwrap()
        .created
        .unwrap();
    let d3_blank = NodeId(d3_erase.0 - 2);
    let d3_paint = NodeId(d3_erase.0 - 1);

    // メインチェーン = [exp, d1_blend, d2_fill, d3_erase]
    let base_snap = sess.head().clone();
    let base_json = base_snap.to_canonical_json().unwrap();
    let base_digest = render_digest(&engine, &base_snap.to_graph(), &plain_in);
    assert_eq!(render_cached_digest(&engine, &sess, &fin_in), base_digest);

    // A. AddNode { at: 1 }（exp と D1 の間）→ D1 の全 4 entry_ports が一括で new_node へ張り替わる
    let inv = sess
        .commit(
            &engine,
            Edit::AddNode {
                at: 1,
                op: "adjust.invert".into(),
                v: 1,
                params: json!({}),
                seed: Some(40),
                extra_inputs: Vec::new(),
            },
            CommitMode::Step,
        )
        .unwrap()
        .created
        .unwrap();
    for nid in [d1_blend, d1_tone, d1_shape, d1_cr] {
        assert_eq!(
            sess.head().node(nid).unwrap().inputs[0],
            PortRef::Node { id: inv },
            "D1 の入口ノード {nid:?} の入力 0 が新ノードへ張り替わること"
        );
    }
    assert!(
        sess.head().shares_node(&base_snap, d1_combine)
            && sess.head().shares_node(&base_snap, d1_refine)
            && sess.head().shares_node(&base_snap, d3_paint),
        "入力が変わらない内部枝ノードは Arc 共有を保つ"
    );
    assert_eq!(
        render_cached_digest(&engine, &sess, &fin_in),
        render_digest(&engine, &sess.head().to_graph(), &plain_in)
    );
    // 1 回の Undo で元へ
    sess.undo().unwrap();
    assert_eq!(sess.head().to_canonical_json().unwrap(), base_json);

    // B. MoveNode で 2 つの連続多ノード BackboneUnit（D1 と D2）を入れ替え：
    //    メインチェーン [exp, d1_blend, d2_fill, d3_erase] → d2_fill を index 1 へ移動 → [exp, d2_fill, d1_blend, d3_erase]
    sess.commit(
        &engine,
        Edit::MoveNode {
            node: d2_fill,
            to: 1,
        },
        CommitMode::Step,
    )
    .unwrap();
    assert_eq!(
        sess.head().node(d2_fill).unwrap().inputs[0],
        PortRef::Node { id: exp }
    );
    assert_eq!(
        sess.head().node(d2_wand).unwrap().inputs[0],
        PortRef::Node { id: exp }
    );
    for nid in [d1_blend, d1_tone, d1_shape, d1_cr] {
        assert_eq!(
            sess.head().node(nid).unwrap().inputs[0],
            PortRef::Node { id: d2_fill },
            "後ろへずれた D1 の全 entry_ports が d2_fill へ張り替わる"
        );
    }
    assert_eq!(
        sess.head().node(d3_erase).unwrap().inputs[0],
        PortRef::Node { id: d1_blend }
    );
    assert!(sess.head().shares_node(&base_snap, d2_refine));
    assert!(sess.head().shares_node(&base_snap, d3_paint));
    assert_eq!(
        render_cached_digest(&engine, &sess, &fin_in),
        render_digest(&engine, &sess.head().to_graph(), &plain_in)
    );

    // C. MoveNode で exp を D2 と D1 の後ろ（index 2）へ移動 → d2_fill が Input(0) に、exp が d1_blend の後ろへ
    sess.commit(
        &engine,
        Edit::MoveNode { node: exp, to: 2 },
        CommitMode::Step,
    )
    .unwrap();
    assert_eq!(
        sess.head().node(d2_fill).unwrap().inputs[0],
        PortRef::Input { id: InputId(0) }
    );
    assert_eq!(
        sess.head().node(d2_wand).unwrap().inputs[0],
        PortRef::Input { id: InputId(0) }
    );
    assert_eq!(
        sess.head().node(exp).unwrap().inputs[0],
        PortRef::Node { id: d1_blend }
    );
    assert_eq!(
        sess.head().node(d3_erase).unwrap().inputs[0],
        PortRef::Node { id: exp }
    );
    assert_eq!(
        render_cached_digest(&engine, &sess, &fin_in),
        render_digest(&engine, &sess.head().to_graph(), &plain_in)
    );

    // D. MoveNode で D3（mask.erase）を先頭 index 0 へ移動 → 0 入力ブランチ（d3_blank, d3_paint）も一緒に先頭へ
    sess.commit(
        &engine,
        Edit::MoveNode {
            node: d3_erase,
            to: 0,
        },
        CommitMode::Step,
    )
    .unwrap();
    assert_eq!(
        sess.head().node(d3_erase).unwrap().inputs[0],
        PortRef::Input { id: InputId(0) }
    );
    assert_eq!(
        sess.head().node(d2_fill).unwrap().inputs[0],
        PortRef::Node { id: d3_erase }
    );
    assert_eq!(
        sess.head().node(d2_wand).unwrap().inputs[0],
        PortRef::Node { id: d3_erase }
    );
    assert_eq!(
        sess.head().to_graph().outputs[0].from,
        PortRef::Node { id: exp }
    );
    assert_eq!(
        render_cached_digest(&engine, &sess, &fin_in),
        render_digest(&engine, &sess.head().to_graph(), &plain_in)
    );

    // Undo 3 回で元の base_snap に完全復帰
    for _ in 0..3 {
        sess.undo().unwrap();
    }
    assert_eq!(sess.head().to_canonical_json().unwrap(), base_json);

    // E. RemoveNode { node: exp }（D1 の直前）→ D1 の全 4 entry_ports が Input(0) へ張り替わる
    sess.commit(&engine, Edit::RemoveNode { node: exp }, CommitMode::Step)
        .unwrap();
    assert!(!node_ids(&sess.head().to_graph()).contains(&exp));
    for nid in [d1_blend, d1_tone, d1_shape, d1_cr] {
        assert_eq!(
            sess.head().node(nid).unwrap().inputs[0],
            PortRef::Input { id: InputId(0) }
        );
    }
    assert_eq!(
        render_cached_digest(&engine, &sess, &fin_in),
        render_digest(&engine, &sess.head().to_graph(), &plain_in)
    );

    // F. RemoveNode { node: d1_blend } → D1 本体＋プライベートブランチ 5 ノードが 1 操作で一括回収され、D2 の全 entry_ports が Input(0) へ
    let before_rm_d1 = sess.head().clone();
    sess.commit(
        &engine,
        Edit::RemoveNode { node: d1_blend },
        CommitMode::Step,
    )
    .unwrap();
    let after_ids = node_ids(&sess.head().to_graph());
    for gone in [d1_blend, d1_tone, d1_shape, d1_cr, d1_combine, d1_refine] {
        assert!(
            !after_ids.contains(&gone),
            "D1 のプライベートブランチ {gone:?} も一括回収されること"
        );
    }
    assert_eq!(
        sess.head().node(d2_fill).unwrap().inputs[0],
        PortRef::Input { id: InputId(0) }
    );
    assert_eq!(
        sess.head().node(d2_wand).unwrap().inputs[0],
        PortRef::Input { id: InputId(0) }
    );
    assert_eq!(
        render_cached_digest(&engine, &sess, &fin_in),
        render_digest(&engine, &sess.head().to_graph(), &plain_in)
    );
    // 1 回の Undo で全 6 ノードが Arc 共有のまま復元
    sess.undo().unwrap();
    assert_eq!(
        sess.head().to_canonical_json().unwrap(),
        before_rm_d1.to_canonical_json().unwrap()
    );
    assert!(sess.head().shares_node(&before_rm_d1, d1_refine));

    // G. 末尾の RemoveNode { node: d3_erase } → d3_blank・d3_paint ごと一括回収され outputs[0] が d2_fill へ
    sess.commit(
        &engine,
        Edit::RemoveNode { node: d3_erase },
        CommitMode::Step,
    )
    .unwrap();
    let after_tail_rm = node_ids(&sess.head().to_graph());
    for gone in [d3_erase, d3_blank, d3_paint] {
        assert!(!after_tail_rm.contains(&gone));
    }
    assert_eq!(
        sess.head().to_graph().outputs[0].from,
        PortRef::Node { id: d2_fill }
    );
    assert_eq!(
        render_cached_digest(&engine, &sess, &fin_in),
        render_digest(&engine, &sess.head().to_graph(), &plain_in)
    );

    // H. メインチェーン idx > 0 に InputRole::Fixed ブランチ（layer.blend(prev, adjust(Input(1)), mask.shape(prev))）がある
    //    BackboneUnit で AddNode・MoveNode・RemoveNode が Input(1) を壊さず動作することを確認する
    let fixed_img = make_image(48, 40, PixelFormat::Rgba8, 77);
    let fixed_hash = Digest([0x77; 32]);
    let mut g_fx = Graph::new_single();
    g_fx.inputs.push(InputSlot {
        id: InputId(1),
        role: InputRole::Fixed { hash: fixed_hash },
        decode: DecodeOptions::default(),
    });
    let fx_exp = g_fx
        .push_linear("adjust.exposure", 1, json!({ "ev": 0.2 }), 1)
        .unwrap();
    let mut s_fx =
        EditSession::open(&engine, &g_fx, Digest([1; 32]), HistoryLimits::default()).unwrap();
    let fx_blend = s_fx
        .commit(
            &engine,
            Edit::InsertSubgraph {
                nodes: vec![
                    SubgraphNode {
                        op: "adjust.exposure".into(),
                        v: 1,
                        params: json!({ "ev": -0.3 }),
                        inputs: vec![SubgraphPort::Input { id: InputId(1) }],
                        seed: Some(50),
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "mask.shape".into(),
                        v: 1,
                        params: rect_shape_params(4, 4, 24, 24),
                        inputs: vec![SubgraphPort::Node { id: fx_exp }],
                        seed: Some(51),
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "layer.blend".into(),
                        v: 1,
                        params: json!({ "mode": "normal", "opacity": 0.7 }),
                        inputs: vec![
                            SubgraphPort::Node { id: fx_exp },
                            SubgraphPort::New { index: 0 },
                            SubgraphPort::New { index: 1 },
                        ],
                        seed: Some(52),
                        enabled: true,
                    },
                ],
                splice: Some(SubgraphSplice::Output {
                    output: OutputId(0),
                    new_index: 2,
                }),
            },
            CommitMode::Step,
        )
        .unwrap()
        .created
        .unwrap();
    let fx_top = NodeId(fx_blend.0 - 2);
    let fx_mask = NodeId(fx_blend.0 - 1);
    let fx_plain = BTreeMap::from([
        (
            InputId(0),
            InputValue {
                value: bg.clone(),
                source: Digest([1; 32]),
            },
        ),
        (
            InputId(1),
            InputValue {
                value: fixed_img.clone(),
                source: fixed_hash,
            },
        ),
    ]);
    let fx_fin = BTreeMap::from([
        (
            InputId(0),
            FingerprintedInput::new(bg.clone(), Digest([1; 32])).unwrap(),
        ),
        (
            InputId(1),
            FingerprintedInput::new(fixed_img, fixed_hash).unwrap(),
        ),
    ]);

    // AddNode（fx_exp と fx_blend の間）：fx_blend・fx_mask は新ノードへ、fx_top は Input(1) を保持
    let fx_inv = s_fx
        .commit(
            &engine,
            Edit::AddNode {
                at: 1,
                op: "adjust.invert".into(),
                v: 1,
                params: json!({}),
                seed: Some(53),
                extra_inputs: Vec::new(),
            },
            CommitMode::Step,
        )
        .unwrap()
        .created
        .unwrap();
    assert_eq!(
        s_fx.head().node(fx_top).unwrap().inputs,
        &[PortRef::Input { id: InputId(1) }],
        "Fixed 入力を読むブランチノードは AddNode 後も Input(1) を維持する"
    );
    assert_eq!(
        s_fx.head().node(fx_mask).unwrap().inputs,
        &[PortRef::Node { id: fx_inv }]
    );
    assert_eq!(
        s_fx.head().node(fx_blend).unwrap().inputs[0],
        PortRef::Node { id: fx_inv }
    );
    assert_eq!(
        render_cached_digest(&engine, &s_fx, &fx_fin),
        render_digest(&engine, &s_fx.head().to_graph(), &fx_plain)
    );

    // MoveNode（fx_blend 単位を先頭 index 0 へ）：fx_blend・fx_mask が Input(0) へ、fx_top は Input(1) を保持
    s_fx.commit(
        &engine,
        Edit::MoveNode {
            node: fx_blend,
            to: 0,
        },
        CommitMode::Step,
    )
    .unwrap();
    assert_eq!(
        s_fx.head().node(fx_top).unwrap().inputs,
        &[PortRef::Input { id: InputId(1) }],
        "Fixed 入力を読むブランチノードは MoveNode 後も Input(1) を維持する"
    );
    assert_eq!(
        s_fx.head().node(fx_mask).unwrap().inputs,
        &[PortRef::Input { id: InputId(0) }]
    );
    assert_eq!(
        s_fx.head().node(fx_blend).unwrap().inputs[0],
        PortRef::Input { id: InputId(0) }
    );
    assert_eq!(
        render_cached_digest(&engine, &s_fx, &fx_fin),
        render_digest(&engine, &s_fx.head().to_graph(), &fx_plain)
    );

    // RemoveNode（fx_blend 単位を削除）：fx_top・fx_mask・fx_blend が一括回収され fx_exp が Input(0) へ
    s_fx.commit(
        &engine,
        Edit::RemoveNode { node: fx_blend },
        CommitMode::Step,
    )
    .unwrap();
    let fx_after_ids = node_ids(&s_fx.head().to_graph());
    for gone in [fx_blend, fx_top, fx_mask] {
        assert!(!fx_after_ids.contains(&gone));
    }
    assert_eq!(
        s_fx.head().node(fx_exp).unwrap().inputs,
        &[PortRef::Input { id: InputId(0) }]
    );
    assert_eq!(
        render_cached_digest(&engine, &s_fx, &fx_fin),
        render_digest(&engine, &s_fx.head().to_graph(), &fx_plain)
    );
}

/// E71-2：非単位の共有分岐点・古いメインチェーンポート跨ぎ・共有ブランチ・複数出力・孤立参照はすべて
/// `IssueCode::BadGraph` で無汚染拒否されること。
#[test]
fn e71_non_unit_shared_branch_points_refused_without_corrupting_state() {
    let engine = engine();

    // Case 1：spine_exp が 2 つの別レイヤー（blend1 と blend2）から共有参照されている非単位共有分岐点
    let mut g1 = Graph::new_single();
    let exp = g1
        .push_linear("adjust.exposure", 1, json!({ "ev": 0.2 }), 1)
        .unwrap();
    // tone1(exp) + blend1(exp, tone1)
    let tone1 = NodeId(2);
    let blend1 = NodeId(3);
    // tone2(exp)（古いメインチェーン exp を跨いで参照！）+ blend2(blend1, tone2)
    let tone2 = NodeId(4);
    let blend2 = NodeId(5);
    g1.nodes.push(Node {
        id: tone1,
        op: "adjust.tone".into(),
        v: 1,
        params: json!({ "contrast": 10.0 }),
        inputs: vec![PortRef::Node { id: exp }],
        seed: 2,
        enabled: true,
        meta: None,
    });
    g1.nodes.push(Node {
        id: blend1,
        op: "layer.blend".into(),
        v: 1,
        params: json!({ "mode": "normal", "opacity": 0.5 }),
        inputs: vec![PortRef::Node { id: exp }, PortRef::Node { id: tone1 }],
        seed: 3,
        enabled: true,
        meta: None,
    });
    g1.nodes.push(Node {
        id: tone2,
        op: "adjust.tone".into(),
        v: 1,
        params: json!({ "contrast": -10.0 }),
        inputs: vec![PortRef::Node { id: exp }],
        seed: 4,
        enabled: true,
        meta: None,
    });
    g1.nodes.push(Node {
        id: blend2,
        op: "layer.blend".into(),
        v: 1,
        params: json!({ "mode": "normal", "opacity": 0.5 }),
        inputs: vec![PortRef::Node { id: blend1 }, PortRef::Node { id: tone2 }],
        seed: 5,
        enabled: true,
        meta: None,
    });
    g1.outputs[0].from = PortRef::Node { id: blend2 };
    g1.next_id = 6;

    let mut s1 =
        EditSession::open(&engine, &g1, Digest([1; 32]), HistoryLimits::default()).unwrap();
    let saved1 = (
        s1.head().to_canonical_json().unwrap(),
        s1.rev(),
        s1.history_len(),
    );
    for bad in [
        Edit::RemoveNode { node: exp },
        Edit::MoveNode { node: exp, to: 1 },
        Edit::MoveNode { node: exp, to: 2 },
        // blend2 は古いメインチェーン exp を跨いでいるため非 BackboneUnit
        Edit::RemoveNode { node: blend2 },
        Edit::MoveNode {
            node: blend2,
            to: 0,
        },
        Edit::MoveNode {
            node: blend2,
            to: 1,
        },
        // blend2 の直前（at = 2）への AddNode も非単位のため拒否
        Edit::AddNode {
            at: 2,
            op: "adjust.invert".into(),
            v: 1,
            params: json!({}),
            seed: None,
            extra_inputs: Vec::new(),
        },
    ] {
        let err = s1
            .commit(&engine, bad.clone(), CommitMode::Step)
            .unwrap_err();
        assert_eq!(invalid_code(&err), Some(IssueCode::BadGraph), "{bad:?}");
        assert_eq!(
            (
                s1.head().to_canonical_json().unwrap(),
                s1.rev(),
                s1.history_len()
            ),
            saved1
        );
    }

    // Case 2：共有ブランチ（shared_mask を blend_a と blend_b が共有）と、非単位ダイヤモンド（prev を複数参照しつつブランチを共有）
    let mut g2 = Graph::new_single();
    let exp2 = g2
        .push_linear("adjust.exposure", 1, json!({ "ev": 0.1 }), 1)
        .unwrap();
    let shared_mask = NodeId(2);
    let tone_a = NodeId(3);
    let blend_a = NodeId(4);
    let blend_b = NodeId(5);
    g2.nodes.push(Node {
        id: shared_mask,
        op: "image.blank".into(),
        v: 1,
        params: json!({ "width": 16, "height": 16, "format": "gray8", "color": [255, 255, 255, 255] }),
        inputs: Vec::new(),
        seed: 2,
        enabled: true,
        meta: None,
    });
    g2.nodes.push(Node {
        id: tone_a,
        op: "adjust.tone".into(),
        v: 1,
        params: json!({ "contrast": 20.0 }),
        inputs: vec![PortRef::Node { id: exp2 }],
        seed: 3,
        enabled: true,
        meta: None,
    });
    g2.nodes.push(Node {
        id: blend_a,
        op: "layer.blend".into(),
        v: 1,
        params: json!({ "mode": "normal", "opacity": 0.5 }),
        inputs: vec![
            PortRef::Node { id: exp2 },
            PortRef::Node { id: tone_a },
            PortRef::Node { id: shared_mask },
        ],
        seed: 4,
        enabled: true,
        meta: None,
    });
    g2.nodes.push(Node {
        id: blend_b,
        op: "mask.erase".into(),
        v: 1,
        params: json!({ "opacity": 0.5 }),
        inputs: vec![
            PortRef::Node { id: blend_a },
            PortRef::Node { id: shared_mask },
        ],
        seed: 5,
        enabled: true,
        meta: None,
    });
    g2.outputs[0].from = PortRef::Node { id: blend_b };
    g2.next_id = 6;

    let mut s2 =
        EditSession::open(&engine, &g2, Digest([2; 32]), HistoryLimits::default()).unwrap();
    let saved2 = s2.head().to_canonical_json().unwrap();
    for bad in [
        // shared_mask を共有する blend_a / blend_b は非単位
        Edit::RemoveNode { node: blend_a },
        Edit::RemoveNode { node: blend_b },
        Edit::MoveNode {
            node: blend_a,
            to: 0,
        },
        // blend_a の直前（at = 1）への AddNode：非単位かつ prev=exp2 を複数参照するため半端に張り替えず拒否
        Edit::AddNode {
            at: 1,
            op: "adjust.invert".into(),
            v: 1,
            params: json!({}),
            seed: None,
            extra_inputs: Vec::new(),
        },
        // exp2 の削除・移動も blend_a が非単位のため tone_a(exp2) が単位外参照となり拒否
        Edit::RemoveNode { node: exp2 },
        Edit::MoveNode { node: exp2, to: 1 },
    ] {
        let err = s2
            .commit(&engine, bad.clone(), CommitMode::Step)
            .unwrap_err();
        assert_eq!(invalid_code(&err), Some(IssueCode::BadGraph), "{bad:?}");
        assert_eq!(s2.head().to_canonical_json().unwrap(), saved2);
    }

    // Case 3：メインチェーン i = 1（prev = exp）でブランチが先頭 Input(0) を直接読む（境界 B_0 跨ぎ）
    let mut g3 = Graph::new_single();
    let exp3 = g3
        .push_linear("adjust.exposure", 1, json!({ "ev": 0.1 }), 1)
        .unwrap();
    let raw_tone = NodeId(2);
    let blend3 = NodeId(3);
    g3.nodes.push(Node {
        id: raw_tone,
        op: "adjust.tone".into(),
        v: 1,
        params: json!({ "contrast": 10.0 }),
        inputs: vec![PortRef::Input { id: InputId(0) }],
        seed: 2,
        enabled: true,
        meta: None,
    });
    g3.nodes.push(Node {
        id: blend3,
        op: "layer.blend".into(),
        v: 1,
        params: json!({ "mode": "normal", "opacity": 0.5 }),
        inputs: vec![PortRef::Node { id: exp3 }, PortRef::Node { id: raw_tone }],
        seed: 3,
        enabled: true,
        meta: None,
    });
    g3.outputs[0].from = PortRef::Node { id: blend3 };
    g3.next_id = 4;

    let mut s3 =
        EditSession::open(&engine, &g3, Digest([3; 32]), HistoryLimits::default()).unwrap();
    for bad in [
        Edit::RemoveNode { node: blend3 },
        Edit::MoveNode {
            node: blend3,
            to: 0,
        },
        Edit::AddNode {
            at: 1,
            op: "adjust.invert".into(),
            v: 1,
            params: json!({}),
            seed: None,
            extra_inputs: Vec::new(),
        },
    ] {
        let err = s3
            .commit(&engine, bad.clone(), CommitMode::Step)
            .unwrap_err();
        assert_eq!(invalid_code(&err), Some(IssueCode::BadGraph), "{bad:?}");
    }

    // Case 4：孤立ノードがプライベートブランチを参照 / 2 つ目の出力がメインチェーンノードを参照
    let mut g4 = Graph::new_single();
    let exp4 = g4
        .push_linear("adjust.exposure", 1, json!({ "ev": 0.2 }), 1)
        .unwrap();
    let tone4 = NodeId(2);
    let blend4 = NodeId(3);
    let detached = NodeId(4);
    g4.nodes.push(Node {
        id: tone4,
        op: "adjust.tone".into(),
        v: 1,
        params: json!({ "contrast": 15.0 }),
        inputs: vec![PortRef::Node { id: exp4 }],
        seed: 2,
        enabled: true,
        meta: None,
    });
    g4.nodes.push(Node {
        id: blend4,
        op: "layer.blend".into(),
        v: 1,
        params: json!({ "mode": "normal", "opacity": 0.5 }),
        inputs: vec![PortRef::Node { id: exp4 }, PortRef::Node { id: tone4 }],
        seed: 3,
        enabled: true,
        meta: None,
    });
    g4.nodes.push(Node {
        id: detached,
        op: "adjust.invert".into(),
        v: 1,
        params: json!({}),
        inputs: vec![PortRef::Node { id: tone4 }],
        seed: 4,
        enabled: true,
        meta: None,
    });
    g4.outputs[0].from = PortRef::Node { id: blend4 };
    g4.outputs.push(OutputSpec {
        id: OutputId(1),
        from: PortRef::Node { id: exp4 },
        format: FormatChoice::Keep,
        quantize: None,
        expand: doc::Expand::One,
    });
    g4.next_id = 5;

    let mut s4 =
        EditSession::open(&engine, &g4, Digest([4; 32]), HistoryLimits::default()).unwrap();
    for bad in [
        Edit::RemoveNode { node: blend4 },
        Edit::RemoveNode { node: exp4 },
        Edit::MoveNode { node: exp4, to: 1 },
    ] {
        let err = s4
            .commit(&engine, bad.clone(), CommitMode::Step)
            .unwrap_err();
        assert_eq!(invalid_code(&err), Some(IssueCode::BadGraph), "{bad:?}");
    }
}

/// E71-3：`doc::compose_at` による分岐・マスク付き調整文書への途中挿入（先頭・中間・末尾・DAG レシピ・非単位拒否）。
#[test]
fn e71_compose_at_mid_inserts_dag_recipes_into_masked_documents() {
    let engine = engine();
    let bg = make_image(48, 40, PixelFormat::Rgba8, 7);
    let plain_in = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: bg.clone(),
            source: Digest([7; 32]),
        },
    )]);

    // base = [exp] → [D1: blend(exp, tone(exp), refine(shape(exp)))] → [D2: mask.erase(D1, shape2(D1))]
    // メインチェーン長 = 3（ノード総数 = 7）
    let mut base = Graph::new_single();
    let exp = base
        .push_linear("adjust.exposure", 1, json!({ "ev": 0.2 }), 1)
        .unwrap();
    base.nodes.push(Node {
        id: NodeId(2),
        op: "adjust.tone".into(),
        v: 1,
        params: json!({ "contrast": 20.0 }),
        inputs: vec![PortRef::Node { id: exp }],
        seed: 2,
        enabled: true,
        meta: None,
    });
    base.nodes.push(Node {
        id: NodeId(3),
        op: "mask.shape".into(),
        v: 1,
        params: rect_shape_params(4, 4, 24, 24),
        inputs: vec![PortRef::Node { id: exp }],
        seed: 3,
        enabled: true,
        meta: None,
    });
    base.nodes.push(Node {
        id: NodeId(4),
        op: "mask.refine".into(),
        v: 1,
        params: json!({ "morph": 0, "feather": 1.0, "invert": false }),
        inputs: vec![PortRef::Node { id: NodeId(3) }],
        seed: 4,
        enabled: true,
        meta: None,
    });
    base.nodes.push(Node {
        id: NodeId(5),
        op: "layer.blend".into(),
        v: 1,
        params: json!({ "mode": "normal", "opacity": 0.8 }),
        inputs: vec![
            PortRef::Node { id: exp },
            PortRef::Node { id: NodeId(2) },
            PortRef::Node { id: NodeId(4) },
        ],
        seed: 5,
        enabled: true,
        meta: None,
    });
    base.nodes.push(Node {
        id: NodeId(6),
        op: "mask.shape".into(),
        v: 1,
        params: rect_shape_params(30, 20, 12, 12),
        inputs: vec![PortRef::Node { id: NodeId(5) }],
        seed: 6,
        enabled: true,
        meta: None,
    });
    base.nodes.push(Node {
        id: NodeId(7),
        op: "mask.erase".into(),
        v: 1,
        params: json!({ "opacity": 0.5 }),
        inputs: vec![
            PortRef::Node { id: NodeId(5) },
            PortRef::Node { id: NodeId(6) },
        ],
        seed: 7,
        enabled: true,
        meta: None,
    });
    base.outputs[0].from = PortRef::Node { id: NodeId(7) };
    base.outputs[0].format = FormatChoice::To {
        format: "png".into(),
        options: json!({}),
    };
    base.next_id = 8;

    let dag_recipe = masked_adjust_recipe(
        0.5,
        FormatChoice::To {
            format: "webp".into(),
            options: json!({}),
        },
    );

    // at = 0, 1, 2, 3（メインチェーン長 3 の全境界）で途中・末尾挿入が通り、KeepBase は png を保つ
    let mut digests = Vec::new();
    for at in 0..=3 {
        let (composed, ids) =
            doc::compose_at(&base, &dag_recipe, at, ComposeOutput::KeepBase).unwrap();
        assert_eq!(ids.len(), 4, "at={at}");
        assert!(composed.check_structure(100).is_empty(), "at={at}");
        assert_eq!(
            composed.nodes.len(),
            base.nodes.len() + dag_recipe.nodes.len()
        );
        assert_eq!(composed.outputs[0].format, base.outputs[0].format);
        // at = 1（exp と D1 の間）では D1 の全 3 entry_ports がレシピ末尾出力へ張り替わる
        if at == 1 {
            let r_out = PortRef::Node { id: ids[3] };
            for nid in [NodeId(2), NodeId(3), NodeId(5)] {
                let n = composed.nodes.iter().find(|x| x.id == nid).unwrap();
                assert_eq!(
                    n.inputs[0], r_out,
                    "at=1: D1 の {nid:?} がレシピ出力を読むこと"
                );
            }
            assert_eq!(composed.outputs[0].from, PortRef::Node { id: NodeId(7) });
        }
        // at = 2（D1 と D2 の間）では D2 の全 2 entry_ports がレシピ出力へ張り替わる
        if at == 2 {
            let r_out = PortRef::Node { id: ids[3] };
            for nid in [NodeId(6), NodeId(7)] {
                let n = composed.nodes.iter().find(|x| x.id == nid).unwrap();
                assert_eq!(
                    n.inputs[0], r_out,
                    "at=2: D2 の {nid:?} がレシピ出力を読むこと"
                );
            }
        }
        // at = 3（末尾）では outputs[0] がレシピ出力になる
        if at == 3 {
            assert_eq!(composed.outputs[0].from, PortRef::Node { id: ids[3] });
        }
        digests.push(render_digest(&engine, &composed, &plain_in));
    }
    // 末尾 compose_at(..., 3, FollowRecipe) は doc::compose と一致する
    let (tail_follow, _) =
        doc::compose_at(&base, &dag_recipe, 3, ComposeOutput::FollowRecipe).unwrap();
    let composed_tail = doc::compose(&base, &dag_recipe).unwrap();
    assert_eq!(tail_follow, composed_tail);
    assert_eq!(
        tail_follow.outputs[0].format,
        FormatChoice::To {
            format: "webp".into(),
            options: json!({}),
        }
    );
    // at = 4（メインチェーン長 3 を超過）は BadGraph
    let err_oob = doc::compose_at(&base, &dag_recipe, 4, ComposeOutput::KeepBase).unwrap_err();
    assert_eq!(invalid_code(&err_oob), Some(IssueCode::BadGraph));

    // 0 入力 image.blank がルートの文書でも doc::compose（末尾への連結）は従来どおり通る
    let mut blank_root = Graph::new_single();
    blank_root.nodes.push(Node {
        id: NodeId(1),
        op: "image.blank".into(),
        v: 1,
        params: json!({ "width": 16, "height": 16, "format": "rgba8", "color": [100, 120, 140, 255] }),
        inputs: Vec::new(),
        seed: 1,
        enabled: true,
        meta: None,
    });
    blank_root.outputs[0].from = PortRef::Node { id: NodeId(1) };
    blank_root.next_id = 2;
    let composed_blank = doc::compose(&blank_root, &dag_recipe).unwrap();
    assert!(composed_blank.check_structure(100).is_empty());
    let _ = render_digest(&engine, &composed_blank, &plain_in);
    assert_eq!(digests.len(), 4);
}

/// E71-4：`Recipe::from_doc` の未到達孤立ノード自動剪定（0 入力 `image.blank`・外された合流ブランチ・未使用 `Fixed` 入力）と
/// 残存参照されている 0 入力ノード／`Fixed` 入力／剪定ノード結び付けの拒否。
#[test]
fn e71_recipe_from_doc_prunes_unreachable_orphans_and_unused_fixed_inputs() {
    let engine = engine();
    let bg = make_image(48, 40, PixelFormat::Rgba8, 13);
    let plain_in = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: bg.clone(),
            source: Digest([13; 32]),
        },
    )]);

    // 文書：Input(0) Primary + Input(1) Fixed
    //   flip(in0) → D1(blend1: tone(flip), refine(shape(flip)))
    //             → D2(blend2: blank(0-in) → paint)
    //             → D3(blend3: exp_fixed(Input(1)))
    //             → exp_tail(blend3)
    let mut doc = Graph::new_single();
    doc.inputs.push(InputSlot {
        id: InputId(1),
        role: InputRole::Fixed {
            hash: Digest([0xaa; 32]),
        },
        decode: DecodeOptions::default(),
    });
    let flip = NodeId(1);
    let d1_tone = NodeId(2);
    let d1_shape = NodeId(3);
    let d1_refine = NodeId(4);
    let d1_blend = NodeId(5);
    let d2_blank = NodeId(6);
    let d2_paint = NodeId(7);
    let d2_blend = NodeId(8);
    let d3_exp_fixed = NodeId(9);
    let d3_blend = NodeId(10);
    let exp_tail = NodeId(11);
    doc.nodes = vec![
        Node {
            id: flip,
            op: "image.flip".into(),
            v: 1,
            params: json!({ "axis": "horizontal" }),
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 1,
            enabled: true,
            meta: None,
        },
        Node {
            id: d1_tone,
            op: "adjust.tone".into(),
            v: 1,
            params: json!({ "contrast": 30.0 }),
            inputs: vec![PortRef::Node { id: flip }],
            seed: 2,
            enabled: true,
            meta: None,
        },
        Node {
            id: d1_shape,
            op: "mask.shape".into(),
            v: 1,
            params: rect_shape_params(4, 4, 24, 24),
            inputs: vec![PortRef::Node { id: flip }],
            seed: 3,
            enabled: true,
            meta: None,
        },
        Node {
            id: d1_refine,
            op: "mask.refine".into(),
            v: 1,
            params: json!({ "morph": 1, "feather": 1.0, "invert": false }),
            inputs: vec![PortRef::Node { id: d1_shape }],
            seed: 4,
            enabled: true,
            meta: None,
        },
        Node {
            id: d1_blend,
            op: "layer.blend".into(),
            v: 2,
            params: json!({ "mode": "normal", "composite": "over", "opacity": 0.8 }),
            inputs: vec![
                PortRef::Node { id: flip },
                PortRef::Node { id: d1_tone },
                PortRef::Node { id: d1_refine },
            ],
            seed: 5,
            enabled: true,
            meta: None,
        },
        Node {
            id: d2_blank,
            op: "image.blank".into(),
            v: 1,
            params: json!({ "width": 48, "height": 40, "format": "gray8", "color": [0, 0, 0, 255] }),
            inputs: Vec::new(),
            seed: 6,
            enabled: true,
            meta: None,
        },
        Node {
            id: d2_paint,
            op: "mask.paint".into(),
            v: 1,
            params: json!({ "actions": [mask_stroke(&[(2, 2), (10, 10)], 4)] }),
            inputs: vec![PortRef::Node { id: d2_blank }],
            seed: 7,
            enabled: true,
            meta: None,
        },
        Node {
            id: d2_blend,
            op: "mask.erase".into(),
            v: 1,
            params: json!({ "opacity": 0.5 }),
            inputs: vec![
                PortRef::Node { id: d1_blend },
                PortRef::Node { id: d2_paint },
            ],
            seed: 8,
            enabled: true,
            meta: None,
        },
        Node {
            id: d3_exp_fixed,
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.3 }),
            inputs: vec![PortRef::Input { id: InputId(1) }],
            seed: 9,
            enabled: true,
            meta: None,
        },
        Node {
            id: d3_blend,
            op: "layer.blend".into(),
            v: 2,
            params: json!({ "mode": "normal", "composite": "over", "opacity": 0.4 }),
            inputs: vec![
                PortRef::Node { id: d2_blend },
                PortRef::Node { id: d3_exp_fixed },
            ],
            seed: 10,
            enabled: true,
            meta: None,
        },
        Node {
            id: exp_tail,
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": -0.2 }),
            inputs: vec![PortRef::Node { id: d3_blend }],
            seed: 11,
            enabled: true,
            meta: None,
        },
    ];
    doc.outputs[0].from = PortRef::Node { id: exp_tail };
    doc.next_id = 12;

    // 1. D1 だけ残す（flip・0 入力 blank を含む D2・Fixed を含む D3・exp_tail を全外し）
    let only_d1 = [d1_tone, d1_shape, d1_refine, d1_blend];
    let r1 = Recipe::from_doc(
        "マスク調整だけ".into(),
        String::new(),
        &doc,
        &|n| only_d1.contains(&n.id),
        false,
        Vec::new(),
    )
    .unwrap();
    assert_eq!(r1.graph.nodes.len(), 4);
    assert_eq!(r1.graph.inputs.len(), 1);
    assert_eq!(r1.graph.inputs[0].role, InputRole::Primary);
    assert!(engine.check_recipe(&r1).unwrap().is_empty());
    let inst1 = engine
        .instantiate(
            &Graph::new_single(),
            &r1,
            &BTreeMap::from([(InputId(0), bg.shape())]),
            &Facts::default(),
        )
        .unwrap();
    assert_ne!(
        render_digest(&engine, &inst1.graph, &plain_in),
        render_digest(&engine, &Graph::new_single(), &plain_in)
    );

    // 2. 合流ノード（d2_blend・d3_blend）だけ外してブランチノードは keep=true のままにしても、未到達ブランチと未使用 Fixed 入力が自動剪定される
    let drop_merges_only = |n: &Node| n.id != d2_blend && n.id != d3_blend;
    let r2 = Recipe::from_doc(
        "合流だけ外し".into(),
        String::new(),
        &doc,
        &drop_merges_only,
        false,
        Vec::new(),
    )
    .unwrap();
    // 残るのは flip, d1_tone, d1_shape, d1_refine, d1_blend, exp_tail の 6 ノード
    assert_eq!(r2.graph.nodes.len(), 6);
    assert_eq!(r2.graph.inputs.len(), 1);
    assert!(engine.check_recipe(&r2).unwrap().is_empty());
    let _ = render_digest(&engine, &r2.graph, &plain_in);

    // 3. D1 の合流 d1_blend だけ外し（d1_tone/shape/refine は keep=true のまま）＋ D2/D3 も外す → exp_tail + flip だけ残る
    let r3 = Recipe::from_doc(
        "D1 合流外し".into(),
        String::new(),
        &doc,
        &|n| n.id != d1_blend && n.id != d2_blend && n.id != d3_blend,
        false,
        Vec::new(),
    )
    .unwrap();
    let ops3: Vec<&str> = r3.graph.nodes.iter().map(|n| n.op.as_str()).collect();
    assert_eq!(ops3, vec!["image.flip", "adjust.exposure"]);

    // 4. 到達可能な d2_paint が参照している 0 入力 d2_blank だけ外す → BadGraph で拒否
    let err_zero = Recipe::from_doc(
        "0入力欠落".into(),
        String::new(),
        &doc,
        &|n| n.id != d2_blank && n.id != d3_blend,
        false,
        Vec::new(),
    )
    .unwrap_err();
    assert_eq!(invalid_code(&err_zero), Some(IssueCode::BadGraph));

    // 5. Fixed 入力を実際に参照する D3 を残す → BadInput で拒否
    let err_fixed = Recipe::from_doc(
        "固定素材込み".into(),
        String::new(),
        &doc,
        &|_| true,
        false,
        Vec::new(),
    )
    .unwrap_err();
    assert_eq!(invalid_code(&err_fixed), Some(IssueCode::BadInput));

    // 6. 剪定されたノード（keep=true だが合流外しで未到達）への結び付け → BadParams で拒否
    let mut doc_bind = Graph::new_single();
    doc_bind.nodes = vec![
        Node {
            id: NodeId(1),
            op: "meta.set_pivot".into(),
            v: 1,
            params: json!({ "pivot": { "x": 0, "y": 0 } }),
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 1,
            enabled: true,
            meta: None,
        },
        Node {
            id: NodeId(2),
            op: "layer.blend".into(),
            v: 1,
            params: json!({ "mode": "normal", "opacity": 0.5 }),
            inputs: vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: NodeId(1) },
            ],
            seed: 2,
            enabled: true,
            meta: None,
        },
    ];
    doc_bind.outputs[0].from = PortRef::Node { id: NodeId(2) };
    doc_bind.next_id = 3;
    let err_pruned_bind = Recipe::from_doc(
        "剪定先結び付け".into(),
        String::new(),
        &doc_bind,
        &|n| n.id == NodeId(1), // blend 外しで NodeId(1) も剪定される
        false,
        vec![Binding {
            node: NodeId(1),
            param: "pivot".into(),
            part: None,
            from: Source::Setting {
                key: SettingKey::Pivot,
            },
        }],
    )
    .unwrap_err();
    assert_eq!(invalid_code(&err_pruned_bind), Some(IssueCode::BadParams));
}

/// E71-5：`recipe/bind.rs`（`Engine::instantiate`・`Engine::instantiate_at`）の DAG 並べ替え・途中挿入後の
/// `NodeId` 結び付け解決、非 DFS 順の並列結び付けブランチ、`Moved` 検査、および E4（エディタ vs 一括）一致。
#[test]
fn e71_instantiate_and_instantiate_at_bind_dag_recipes_correctly() {
    let engine = engine();
    let bg = make_image(48, 40, PixelFormat::Rgba8, 21);
    let shapes = BTreeMap::from([(InputId(0), bg.shape())]);
    let plain_in = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: bg.clone(),
            source: Digest([21; 32]),
        },
    )]);
    let fin_in = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(bg.clone(), Digest([21; 32])).unwrap(),
    )]);
    let facts = Facts {
        grid: Some(GridParam {
            cell_w: 16,
            cell_h: 16,
            offset_x: 0,
            offset_y: 0,
            gap_x: 0,
            gap_y: 0,
        }),
        pivot: Some(PivotFact { x: 11.7, y: 19.2 }),
        loop_range: None,
        frame_ms: Some(120),
    };

    // 1. マスク付き調整ダイヤモンドの直後に meta.set_pivot を結び付けた DAG レシピ（非 DFS 順で並べる）
    let mut dag_bound_g = Graph::new_single();
    dag_bound_g.nodes = vec![
        Node {
            id: NodeId(1),
            op: "mask.color_range".into(),
            v: 1,
            params: json!({ "color": [220, 50, 40], "tolerance": 50, "softness": 10 }),
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 1,
            enabled: true,
            meta: None,
        },
        Node {
            id: NodeId(2),
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.4 }),
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 2,
            enabled: true,
            meta: None,
        },
        Node {
            id: NodeId(3),
            op: "mask.refine".into(),
            v: 1,
            params: json!({ "morph": 0, "feather": 1.0, "invert": false }),
            inputs: vec![PortRef::Node { id: NodeId(1) }],
            seed: 3,
            enabled: true,
            meta: None,
        },
        Node {
            id: NodeId(4),
            op: "layer.blend".into(),
            v: 1,
            params: json!({ "mode": "normal", "opacity": 0.75 }),
            inputs: vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: NodeId(2) },
                PortRef::Node { id: NodeId(3) },
            ],
            seed: 4,
            enabled: true,
            meta: None,
        },
        Node {
            id: NodeId(5),
            op: "meta.set_pivot".into(),
            v: 1,
            params: json!({ "pivot": null }),
            inputs: vec![PortRef::Node { id: NodeId(4) }],
            seed: 5,
            enabled: true,
            meta: None,
        },
    ];
    dag_bound_g.outputs[0].from = PortRef::Node { id: NodeId(5) };
    dag_bound_g.next_id = 6;

    let dag_bound_recipe = Recipe::new(
        "マスク調整＋ピボット".into(),
        String::new(),
        RecipeKind::Each,
        dag_bound_g,
        vec![Binding {
            node: NodeId(5),
            param: "pivot".into(),
            part: None,
            from: Source::Setting {
                key: SettingKey::Pivot,
            },
        }],
    )
    .unwrap();

    // base 文書 = exp → D1（マスク付き調整）→ flip
    let mut base = Graph::new_single();
    let exp = base
        .push_linear("adjust.exposure", 1, json!({ "ev": 0.1 }), 1)
        .unwrap();
    base.nodes.push(Node {
        id: NodeId(2),
        op: "adjust.tone".into(),
        v: 1,
        params: json!({ "contrast": 15.0 }),
        inputs: vec![PortRef::Node { id: exp }],
        seed: 2,
        enabled: true,
        meta: None,
    });
    base.nodes.push(Node {
        id: NodeId(3),
        op: "mask.shape".into(),
        v: 1,
        params: rect_shape_params(4, 4, 20, 20),
        inputs: vec![PortRef::Node { id: exp }],
        seed: 3,
        enabled: true,
        meta: None,
    });
    base.nodes.push(Node {
        id: NodeId(4),
        op: "layer.blend".into(),
        v: 1,
        params: json!({ "mode": "normal", "opacity": 0.8 }),
        inputs: vec![
            PortRef::Node { id: exp },
            PortRef::Node { id: NodeId(2) },
            PortRef::Node { id: NodeId(3) },
        ],
        seed: 4,
        enabled: true,
        meta: None,
    });
    base.nodes.push(Node {
        id: NodeId(5),
        op: "image.flip".into(),
        v: 1,
        params: json!({ "axis": "horizontal" }),
        inputs: vec![PortRef::Node { id: NodeId(4) }],
        seed: 5,
        enabled: true,
        meta: None,
    });
    base.outputs[0].from = PortRef::Node { id: NodeId(5) };
    base.outputs[0].format = FormatChoice::To {
        format: "png".into(),
        options: json!({}),
    };
    base.next_id = 6;

    // 末尾 instantiate
    let inst_tail = engine
        .instantiate(&base, &dag_bound_recipe, &shapes, &facts)
        .unwrap();
    let pv_tail_id = NodeId(5 + base.next_id);
    let pv_tail = inst_tail
        .graph
        .nodes
        .iter()
        .find(|n| n.id == pv_tail_id)
        .unwrap();
    assert_eq!(pv_tail.params, json!({ "pivot": { "x": 11, "y": 19 } }));

    // 途中 instantiate_at（at = 1：exp と D1 の間、DFS 再整列が走る！）
    let (inst_mid, inserted) = engine
        .instantiate_at(
            &base,
            &dag_bound_recipe,
            1,
            ComposeOutput::KeepBase,
            &shapes,
            &facts,
        )
        .unwrap();
    assert_eq!(inserted.len(), 5);
    assert_eq!(inst_mid.graph.outputs[0].format, base.outputs[0].format);
    let pv_mid_id = inserted[4];
    let pv_mid = inst_mid
        .graph
        .nodes
        .iter()
        .find(|n| n.id == pv_mid_id)
        .unwrap();
    assert_eq!(pv_mid.params, json!({ "pivot": { "x": 11, "y": 19 } }));
    // D1 の全 3 entry_ports が pv_mid_id を読む
    for nid in [NodeId(2), NodeId(3), NodeId(4)] {
        let n = inst_mid.graph.nodes.iter().find(|x| x.id == nid).unwrap();
        assert_eq!(n.inputs[0], PortRef::Node { id: pv_mid_id });
    }
    // E4：EditSession（Replace → compile_snapshot → render_cached）と一括（load → compile → render）の一致
    let sess = EditSession::open(
        &engine,
        &inst_mid.graph,
        Digest([21; 32]),
        HistoryLimits::default(),
    )
    .unwrap();
    let ed_digest = render_cached_digest(&engine, &sess, &fin_in);
    let loaded = engine
        .load(&inst_mid.graph.to_canonical_json().unwrap())
        .unwrap();
    let bk_digest = render_digest(&engine, &loaded, &plain_in);
    assert_eq!(ed_digest, bk_digest);

    // 2. 非 DFS 順の 2 並列結び付けブランチを持つ DAG レシピ（DFS 再整列で順序が入れ替わっても未解決兄弟で落ちない）
    let mut twin_g = Graph::new_single();
    twin_g.nodes = vec![
        Node {
            id: NodeId(1),
            op: "meta.set_grid".into(),
            v: 1,
            params: json!({ "grid": null }),
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 1,
            enabled: true,
            meta: None,
        },
        Node {
            id: NodeId(2),
            op: "meta.set_pivot".into(),
            v: 1,
            params: json!({ "pivot": null }),
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 2,
            enabled: true,
            meta: None,
        },
        // inputs[0] = Node(2)（pivot）、inputs[1] = Node(1)（grid）→ DFS 順は [Node(2), Node(1), Node(3)] で反転！
        Node {
            id: NodeId(3),
            op: "layer.blend".into(),
            v: 1,
            params: json!({ "mode": "normal", "opacity": 0.5 }),
            inputs: vec![
                PortRef::Node { id: NodeId(2) },
                PortRef::Node { id: NodeId(1) },
            ],
            seed: 3,
            enabled: true,
            meta: None,
        },
    ];
    twin_g.outputs[0].from = PortRef::Node { id: NodeId(3) };
    twin_g.next_id = 4;
    let twin_recipe = Recipe::new(
        "逆順並列結び付け".into(),
        String::new(),
        RecipeKind::Each,
        twin_g,
        vec![
            Binding {
                node: NodeId(1),
                param: "grid".into(),
                part: None,
                from: Source::Setting {
                    key: SettingKey::Grid,
                },
            },
            Binding {
                node: NodeId(2),
                param: "pivot".into(),
                part: None,
                from: Source::Setting {
                    key: SettingKey::Pivot,
                },
            },
        ],
    )
    .unwrap();
    let (inst_twin, twin_ids) = engine
        .instantiate_at(
            &base,
            &twin_recipe,
            1,
            ComposeOutput::KeepBase,
            &shapes,
            &facts,
        )
        .unwrap();
    assert_eq!(twin_ids.len(), 3);
    assert_eq!(
        inst_twin
            .graph
            .nodes
            .iter()
            .find(|n| n.id == twin_ids[0])
            .unwrap()
            .params["grid"]["cellW"],
        json!(16)
    );
    assert_eq!(
        inst_twin
            .graph
            .nodes
            .iter()
            .find(|n| n.id == twin_ids[1])
            .unwrap()
            .params["pivot"],
        json!({ "x": 11, "y": 19 })
    );

    // 3. マスク付き調整ダイヤモンドの前に image.pad があると、後ろの meta.set_grid は Moved で拒否される
    let mut moved_g = Graph::new_single();
    moved_g.nodes = vec![
        Node {
            id: NodeId(1),
            op: "image.pad".into(),
            v: 1,
            params: json!({
                "top": { "px": 1 }, "right": { "px": 1 }, "bottom": { "px": 1 }, "left": { "px": 1 },
                "fill": null
            }),
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 1,
            enabled: true,
            meta: None,
        },
        Node {
            id: NodeId(2),
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.3 }),
            inputs: vec![PortRef::Node { id: NodeId(1) }],
            seed: 2,
            enabled: true,
            meta: None,
        },
        Node {
            id: NodeId(3),
            op: "mask.shape".into(),
            v: 1,
            params: rect_shape_params(0, 0, 16, 16),
            inputs: vec![PortRef::Node { id: NodeId(1) }],
            seed: 3,
            enabled: true,
            meta: None,
        },
        Node {
            id: NodeId(4),
            op: "layer.blend".into(),
            v: 1,
            params: json!({ "mode": "normal", "opacity": 0.8 }),
            inputs: vec![
                PortRef::Node { id: NodeId(1) },
                PortRef::Node { id: NodeId(2) },
                PortRef::Node { id: NodeId(3) },
            ],
            seed: 4,
            enabled: true,
            meta: None,
        },
        Node {
            id: NodeId(5),
            op: "meta.set_grid".into(),
            v: 1,
            params: json!({ "grid": null }),
            inputs: vec![PortRef::Node { id: NodeId(4) }],
            seed: 5,
            enabled: true,
            meta: None,
        },
    ];
    moved_g.outputs[0].from = PortRef::Node { id: NodeId(5) };
    moved_g.next_id = 6;
    let moved_recipe = Recipe::new(
        "pad後マスク調整＋格子".into(),
        String::new(),
        RecipeKind::Each,
        moved_g,
        vec![Binding {
            node: NodeId(5),
            param: "grid".into(),
            part: None,
            from: Source::Setting {
                key: SettingKey::Grid,
            },
        }],
    )
    .unwrap();
    match engine.instantiate(&Graph::new_single(), &moved_recipe, &shapes, &facts) {
        Err(BindError::Moved { node, param, by }) => {
            assert_eq!((node, param.as_str(), by), (NodeId(5), "grid", NodeId(1)));
        }
        other => panic!("Moved のはず: {other:?}"),
    }

    // 4. base の後半だけに Fixed 入力がある場合でも、手前のメインチェーン添字 at = 1 では
    //    doc::backbone_prefix と Engine::instantiate_at が Primary のみの shapes で安全に解決できる
    let mut base_with_later_fixed = base.clone();
    base_with_later_fixed.inputs.push(InputSlot {
        id: InputId(1),
        role: InputRole::Fixed {
            hash: Digest([0xcc; 32]),
        },
        decode: DecodeOptions::default(),
    });
    base_with_later_fixed.nodes.push(Node {
        id: NodeId(6),
        op: "layer.blend".into(),
        v: 1,
        params: json!({ "mode": "normal", "opacity": 0.5 }),
        inputs: vec![
            PortRef::Node { id: NodeId(5) },
            PortRef::Input { id: InputId(1) },
        ],
        seed: 6,
        enabled: true,
        meta: None,
    });
    base_with_later_fixed.outputs[0].from = PortRef::Node { id: NodeId(6) };
    base_with_later_fixed.next_id = 7;

    let prefix_1 = doc::backbone_prefix(&base_with_later_fixed, 1).unwrap();
    assert_eq!(prefix_1.inputs.len(), 1);
    assert_eq!(prefix_1.inputs[0].id, InputId(0));
    assert!(engine.compile(&prefix_1, &shapes).is_ok());
    let (inst_later, _) = engine
        .instantiate_at(
            &base_with_later_fixed,
            &dag_bound_recipe,
            1,
            ComposeOutput::KeepBase,
            &shapes,
            &facts,
        )
        .unwrap();
    assert_eq!(inst_later.graph.inputs.len(), 2);

    // 5. DAG レシピ内の 0 入力ノード（image.blank）下流への SettingKey::Pivot 結び付けは
    //    元の入力座標系と切り離されているため BindError::Moved で拒否される
    let mut blank_branch_g = Graph::new_single();
    blank_branch_g.nodes = vec![
        Node {
            id: NodeId(1),
            op: "image.blank".into(),
            v: 1,
            params: json!({ "width": 32, "height": 32, "format": "rgba8" }),
            inputs: Vec::new(),
            seed: 1,
            enabled: true,
            meta: None,
        },
        Node {
            id: NodeId(2),
            op: "meta.set_pivot".into(),
            v: 1,
            params: json!({ "pivot": null }),
            inputs: vec![PortRef::Node { id: NodeId(1) }],
            seed: 2,
            enabled: true,
            meta: None,
        },
        Node {
            id: NodeId(3),
            op: "layer.blend".into(),
            v: 1,
            params: json!({ "mode": "normal", "opacity": 0.5 }),
            inputs: vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: NodeId(2) },
            ],
            seed: 3,
            enabled: true,
            meta: None,
        },
    ];
    blank_branch_g.outputs[0].from = PortRef::Node { id: NodeId(3) };
    blank_branch_g.next_id = 4;
    let blank_branch_recipe = Recipe::new(
        "空白枝ピボット結び付け".into(),
        String::new(),
        RecipeKind::Each,
        blank_branch_g,
        vec![Binding {
            node: NodeId(2),
            param: "pivot".into(),
            part: None,
            from: Source::Setting {
                key: SettingKey::Pivot,
            },
        }],
    )
    .unwrap();
    match engine.instantiate(&Graph::new_single(), &blank_branch_recipe, &shapes, &facts) {
        Err(BindError::Moved { node, param, by }) => {
            assert_eq!((node, param.as_str(), by), (NodeId(2), "pivot", NodeId(1)));
        }
        other => panic!("0 入力 image.blank 下流の結び付けは Moved で拒否されるはず: {other:?}"),
    }
}
