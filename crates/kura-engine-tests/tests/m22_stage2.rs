//! M22 段 2（レイヤー文書構造・クリッピング座標不変条件・通過／分離グループ・E18/E31/E32/E4 結合）のエンジン受け入れテスト（E73。docs/editing.md §22.3・§17）。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;

use kura_engine::doc::{
    DecodeOptions, Graph, InputId, InputRole, InputSlot, LayerRole, Node, NodeId, NodeMeta,
    OutputId, PortRef, WorkingColorSpace,
};
use kura_engine::geom::{IPoint, IRect};
use kura_engine::paint::stroke::{Brush, BrushShape};
use kura_engine::paint::{Blend, PaintAction, PaintColor, PointList, Tool};
use kura_engine::render::area::AreaRequest;
use kura_engine::render::cache::{FingerprintedInput, NodeCache, RenderOptions};
use kura_engine::render::region::Area;
use kura_engine::render::{Engine, InputValue};
use kura_engine::session::{CommitMode, Edit, EditSession, HistoryLimits, NodeParamUpdate};
use kura_engine::testgen::InputGen;
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster, Value};
use kura_engine::{Digest, NoMonitor, Shape};
use kura_test_support::testing::region::check_region_and_delta_multi;
use serde_json::json;

fn solid_rgba8(w: u32, h: u32, rgba: [u8; 4]) -> Value {
    let mut rows = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for _ in 0..(w as usize) * (h as usize) {
        rows.extend_from_slice(&rgba);
    }
    let px = Raster::from_rows(w, h, PixelFormat::Rgba8, None, &rows).unwrap();
    Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta::default(),
    }))
}

fn pixel_rgba8(v: &Value, x: u32, y: u32) -> [u8; 4] {
    let Value::Image(img) = v else {
        panic!("expected Image");
    };
    let rows = img.px.to_rows().unwrap();
    let idx = ((y as usize) * (img.px.width() as usize) + (x as usize)) * 4;
    [rows[idx], rows[idx + 1], rows[idx + 2], rows[idx + 3]]
}

fn stroke_json(points: &[(i64, i64)], rgba: [u8; 4], size: u8) -> serde_json::Value {
    serde_json::to_value(PaintAction::Stroke {
        tool: Tool::Pen,
        color: Some(PaintColor::Rgba(rgba)),
        blend: Blend::Over,
        brush: Brush {
            shape: BrushShape::Square,
            size,
        },
        pixel_perfect: false,
        frame: 0,
        points: PointList(points.iter().map(|&(x, y)| IPoint { x, y }).collect()),
    })
    .unwrap()
}

fn push_node(
    g: &mut Graph,
    op: &str,
    v: u16,
    inputs: Vec<PortRef>,
    params: serde_json::Value,
    meta: Option<NodeMeta>,
) -> NodeId {
    let id = NodeId(g.next_id);
    g.next_id += 1;
    g.nodes.push(Node {
        id,
        op: op.to_string(),
        v,
        params,
        inputs,
        seed: u64::from(id.0),
        enabled: true,
        meta,
    });
    id
}

fn blend_params(mode: &str, opacity: f64, ox: i64, oy: i64, composite: &str) -> serde_json::Value {
    json!({
        "mode": mode,
        "opacity": opacity,
        "offset": { "x": ox, "y": oy },
        "composite": composite,
    })
}

/// E73-1：クリッピング座標不変条件（監査 C2）。
/// 基底 L0（小サイズ画像・非ゼロオフセット `(10, 6)`）をキャンバス寸法の疎 `image.blank` 上へ配置し、
/// キャンバス座標のクリップ子 L1（画像 `offset = (12, 8)`）およびクリップ調整 L2（`adjust.exposure`）を
/// `composite = "atop"` で重ねたとき、クリップ子が厳密にキャンバス座標で L0 の非透明領域にだけクリップされる。
#[test]
fn e73_clipping_coordinate_invariance_with_small_offset_base() {
    let engine = Engine::new().unwrap();
    let canvas_w = 40u32;
    let canvas_h = 30u32;
    // 背景：青一色 (40x30)
    let bg = solid_rgba8(canvas_w, canvas_h, [20, 40, 200, 255]);
    // L0：小サイズ 12x10 の不透明白 (offset = (10, 6) → キャンバス [10..22, 6..16))
    let l0_img = solid_rgba8(12, 10, [180, 180, 180, 255]);
    // L1：小サイズ 20x10 の純赤 (offset = (14, 4) → キャンバス [14..34, 4..14))
    // L0 との重なりは厳密に [14..22, 6..14)
    let l1_img = solid_rgba8(20, 10, [240, 30, 30, 255]);

    let mut g = Graph::new_single();
    g.inputs.push(InputSlot {
        id: InputId(1),
        role: InputRole::Fixed {
            hash: Digest([1u8; 32]),
        },
        decode: DecodeOptions::default(),
    });
    g.inputs.push(InputSlot {
        id: InputId(2),
        role: InputRole::Fixed {
            hash: Digest([2u8; 32]),
        },
        decode: DecodeOptions::default(),
    });

    // B0 = image.blank(40, 30, rgba8, [0,0,0,0])
    let b0 = push_node(
        &mut g,
        "image.blank",
        1,
        vec![],
        json!({ "width": canvas_w, "height": canvas_h, "format": "rgba8", "color": [0, 0, 0, 0] }),
        None,
    );
    // L0_place = layer.blend(B0, Input(1), normal, 1.0, (10, 6), over)
    let l0_place = push_node(
        &mut g,
        "layer.blend",
        2,
        vec![PortRef::Node { id: b0 }, PortRef::Input { id: InputId(1) }],
        blend_params("normal", 1.0, 10, 6, "over"),
        Some(NodeMeta {
            name: None,
            locked: false,
            role: Some(LayerRole::Image),
        }),
    );
    // L1 = layer.blend(L0_place, Input(2), normal, 1.0, (14, 4), atop)
    let l1 = push_node(
        &mut g,
        "layer.blend",
        2,
        vec![
            PortRef::Node { id: l0_place },
            PortRef::Input { id: InputId(2) },
        ],
        blend_params("normal", 1.0, 14, 4, "atop"),
        Some(NodeMeta {
            name: Some("クリップ画像".into()),
            locked: false,
            role: Some(LayerRole::Image),
        }),
    );
    // L2 = クリップ調整（L1 の出力を明るくして atop で重ねる）
    let adj = push_node(
        &mut g,
        "adjust.exposure",
        1,
        vec![PortRef::Node { id: l1 }],
        json!({ "ev": 0.5 }),
        None,
    );
    let l2 = push_node(
        &mut g,
        "layer.blend",
        2,
        vec![PortRef::Node { id: l1 }, PortRef::Node { id: adj }],
        blend_params("normal", 1.0, 0, 0, "atop"),
        Some(NodeMeta {
            name: Some("クリップ露出".into()),
            locked: false,
            role: Some(LayerRole::Adjustment),
        }),
    );
    // 親メインチェーン合流：base_blend(Input(0), L2, normal, 1.0, (0, 0), over)
    let base_blend = push_node(
        &mut g,
        "layer.blend",
        2,
        vec![PortRef::Input { id: InputId(0) }, PortRef::Node { id: l2 }],
        blend_params("normal", 1.0, 0, 0, "over"),
        Some(NodeMeta {
            name: Some("基底".into()),
            locked: false,
            role: Some(LayerRole::ClippedBase),
        }),
    );
    g.outputs[0].from = PortRef::Node { id: base_blend };
    g.sort_dfs().unwrap();

    let shapes = BTreeMap::from([
        (InputId(0), bg.shape()),
        (InputId(1), l0_img.shape()),
        (InputId(2), l1_img.shape()),
    ]);
    let inputs = BTreeMap::from([
        (
            InputId(0),
            InputValue {
                value: bg,
                source: Digest([0u8; 32]),
            },
        ),
        (
            InputId(1),
            InputValue {
                value: l0_img,
                source: Digest([1u8; 32]),
            },
        ),
        (
            InputId(2),
            InputValue {
                value: l1_img,
                source: Digest([2u8; 32]),
            },
        ),
    ]);
    let plan = engine.compile(&g, &shapes).unwrap();
    let out = engine.render(&plan, &inputs, &NoMonitor).unwrap();
    let img = &out.outputs[0].value;

    // 1. L0 の外（(5, 5) や L1 だけがある (25, 8)）は背景青が 1 ビットも変わらない！
    assert_eq!(pixel_rgba8(img, 5, 5), [20, 40, 200, 255]);
    assert_eq!(pixel_rgba8(img, 25, 8), [20, 40, 200, 255]);
    assert_eq!(pixel_rgba8(img, 16, 4), [20, 40, 200, 255]);

    // 2. L0 単独領域 (11, 10) は L0 白＋露出 +0.5EV（明るく、無彩色のまま）
    let p_l0 = pixel_rgba8(img, 11, 10);
    assert!(p_l0[0] > 180 && p_l0[0] == p_l0[1] && p_l0[1] == p_l0[2] && p_l0[3] == 255);

    // 3. L0 ∩ L1 領域 (16, 10) は L1 赤＋露出 +0.5EV（R が支配的）
    let p_both = pixel_rgba8(img, 16, 10);
    assert!(p_both[0] > 240 && p_both[1] < 80 && p_both[2] < 80 && p_both[3] == 255);

    // E18：全タイル部分描画（render_area）と全体描画の一致
    let fp_inputs: BTreeMap<InputId, FingerprintedInput> = inputs
        .iter()
        .map(|(&id, iv)| {
            (
                id,
                FingerprintedInput::new(iv.value.clone(), iv.source).unwrap(),
            )
        })
        .collect();
    let mut cache = NodeCache::new(32 << 20);
    let area = Area::rect(0, IRect::new(8, 4, 20, 14));
    let ar = engine
        .render_area(
            &plan,
            &fp_inputs,
            &mut cache,
            &AreaRequest {
                output: OutputId(0),
                area,
            },
            None,
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(ar.stats.fallbacks, 0);
    for y in 4..18u32 {
        for x in 8..28u32 {
            let full_px = pixel_rgba8(img, x, y);
            let exact = ar.value.exact().unwrap();
            assert_eq!(pixel_rgba8(exact, x, y), full_px, "at ({x},{y})");
        }
    }
}

/// E73-2：通過グループ（`PassThroughGroup`）と分離グループ（`IsolatedGroup`）の意味の差、および
/// 4 種レイヤー混在 DAG の E18・E31・E32（1/3/16 スレッド決定性・レベル 0..=2）・E4 一致。
#[test]
fn e73_pass_through_vs_isolated_group_and_multi_layer_invariants() {
    let engine = Engine::new().unwrap();
    let bg = solid_rgba8(64, 48, [80, 100, 120, 255]);
    let stamp = InputGen::PixelSprite {
        w: 24,
        h: 24,
        fmt: PixelFormat::Rgba8,
        seed: 74,
    }
    .generate()
    .unwrap();

    // 共通グラフ構築器：グループ内に「乗算の画素レイヤー」＋「露出 +1.0 の調整レイヤー」を置く
    let build = |pass_through: bool| -> Graph {
        let mut g = Graph::new_single();
        g.working_color_space = Some(WorkingColorSpace::Srgb);
        g.inputs.push(InputSlot {
            id: InputId(1),
            role: InputRole::Fixed {
                hash: Digest([9u8; 32]),
            },
            decode: DecodeOptions::default(),
        });
        let p_in = PortRef::Input { id: InputId(0) };
        let child_base = if pass_through {
            p_in
        } else {
            let g0 = push_node(
                &mut g,
                "image.blank",
                1,
                vec![],
                json!({ "width": 64, "height": 48, "format": "rgba8", "color": [0, 0, 0, 0] }),
                None,
            );
            PortRef::Node { id: g0 }
        };

        // 子 1：画像レイヤー（乗算, offset=(8, 6)）
        let c1 = push_node(
            &mut g,
            "layer.blend",
            2,
            vec![child_base, PortRef::Input { id: InputId(1) }],
            blend_params("multiply", 0.85, 8, 6, "over"),
            Some(NodeMeta {
                name: Some("スタンプ".into()),
                locked: false,
                role: Some(LayerRole::Image),
            }),
        );
        // 子 2：画素レイヤー（ブラシ描画）
        let pb = push_node(
            &mut g,
            "image.blank",
            1,
            vec![],
            json!({ "width": 64, "height": 48, "format": "rgba8", "color": [0, 0, 0, 0] }),
            None,
        );
        let pp = push_node(
            &mut g,
            "paint.actions",
            1,
            vec![PortRef::Node { id: pb }],
            json!({ "actions": [stroke_json(&[(10, 10), (40, 30)], [250, 120, 30, 220], 4)] }),
            None,
        );
        let c2 = push_node(
            &mut g,
            "layer.blend",
            2,
            vec![PortRef::Node { id: c1 }, PortRef::Node { id: pp }],
            blend_params("screen", 0.7, 4, -2, "over"),
            Some(NodeMeta {
                name: Some("手描き".into()),
                locked: false,
                role: Some(LayerRole::Pixel),
            }),
        );
        // 子 3：調整レイヤー（露出 +0.8）
        let adj = push_node(
            &mut g,
            "adjust.exposure",
            1,
            vec![PortRef::Node { id: c2 }],
            json!({ "ev": 0.8 }),
            None,
        );
        let c3 = push_node(
            &mut g,
            "layer.blend",
            2,
            vec![PortRef::Node { id: c2 }, PortRef::Node { id: adj }],
            blend_params("normal", 1.0, 0, 0, "over"),
            Some(NodeMeta {
                name: Some("露出調整".into()),
                locked: false,
                role: Some(LayerRole::Adjustment),
            }),
        );

        // グループ出口
        let group_exit = if pass_through {
            push_node(
                &mut g,
                "layer.blend",
                2,
                vec![p_in, PortRef::Node { id: c3 }],
                blend_params("normal", 0.75, 0, 0, "mix"),
                Some(NodeMeta {
                    name: Some("通過グループ".into()),
                    locked: false,
                    role: Some(LayerRole::PassThroughGroup),
                }),
            )
        } else {
            push_node(
                &mut g,
                "layer.blend",
                2,
                vec![p_in, PortRef::Node { id: c3 }],
                blend_params("normal", 0.75, 0, 0, "over"),
                Some(NodeMeta {
                    name: Some("分離グループ".into()),
                    locked: false,
                    role: Some(LayerRole::IsolatedGroup),
                }),
            )
        };
        g.outputs[0].from = PortRef::Node { id: group_exit };
        g.sort_dfs().unwrap();
        g
    };

    let g_pass = build(true);
    let g_iso = build(false);

    let shapes: BTreeMap<InputId, Shape> =
        BTreeMap::from([(InputId(0), bg.shape()), (InputId(1), stamp.shape())]);
    let raw_inputs = BTreeMap::from([
        (
            InputId(0),
            InputValue {
                value: bg.clone(),
                source: Digest([7u8; 32]),
            },
        ),
        (
            InputId(1),
            InputValue {
                value: stamp.clone(),
                source: Digest([9u8; 32]),
            },
        ),
    ]);
    let fp_inputs: BTreeMap<InputId, FingerprintedInput> = raw_inputs
        .iter()
        .map(|(&id, iv)| {
            (
                id,
                FingerprintedInput::new(iv.value.clone(), iv.source).unwrap(),
            )
        })
        .collect();

    let p_pass = engine.compile(&g_pass, &shapes).unwrap();
    let p_iso = engine.compile(&g_iso, &shapes).unwrap();
    let r_pass = engine.render(&p_pass, &raw_inputs, &NoMonitor).unwrap();
    let r_iso = engine.render(&p_iso, &raw_inputs, &NoMonitor).unwrap();

    // 通過グループは背景全体へ露出 +0.8 が透過するため、スタンプ・ストロークの外の背景画素 (2, 2) も明るくなる。
    // 一方、分離グループは透明下地内だけで露出が効くため、背景画素 (2, 2) は元と 1 ビット完全一致！
    assert_eq!(
        pixel_rgba8(&r_iso.outputs[0].value, 2, 2),
        pixel_rgba8(&bg, 2, 2)
    );
    assert_ne!(
        pixel_rgba8(&r_pass.outputs[0].value, 2, 2),
        pixel_rgba8(&bg, 2, 2)
    );

    // E18・E31：両グループ DAG で check_region_and_delta_multi 検証
    let raw_vals = BTreeMap::from([(InputId(0), bg.clone()), (InputId(1), stamp.clone())]);
    check_region_and_delta_multi(&engine, &g_pass, &raw_vals, 731).expect("pass-through E18/E31");
    check_region_and_delta_multi(&engine, &g_iso, &raw_vals, 732).expect("isolated E18/E31");

    // E32：1・3・16 スレッド決定性（等倍および縮小レベル 1・2）
    for plan in [&p_pass, &p_iso] {
        for level in 0..=2u8 {
            let lp = engine.plan_level(plan, level).unwrap();
            let mut prev_bytes: Option<Vec<u8>> = None;
            for threads in [1usize, 3, 16] {
                let pool = rayon::ThreadPoolBuilder::new()
                    .num_threads(threads)
                    .build()
                    .unwrap();
                let rendered = pool.install(|| {
                    let mut cache = NodeCache::new(64 << 20);
                    engine
                        .render_cached(
                            &lp.plan,
                            &fp_inputs,
                            &mut cache,
                            &RenderOptions::default(),
                            &NoMonitor,
                        )
                        .unwrap()
                });
                let Value::Image(img) = rendered.outputs[0].value.clone() else {
                    panic!("expected image");
                };
                let rows = img.px.to_rows().unwrap();
                if let Some(ref expected) = prev_bytes {
                    assert_eq!(&rows, expected, "level={level} threads={threads}");
                } else {
                    prev_bytes = Some(rows);
                }
            }
        }
    }

    // E31＋E4＋SetNodeMeta 0 タイル再描画＋SetMultiParams 1 回の Undo
    let mut sess = EditSession::open(
        &engine,
        &g_pass,
        Digest([7u8; 32]),
        HistoryLimits::default(),
    )
    .unwrap();
    let p0 = engine
        .compile_snapshot(sess.current(), &shapes, None)
        .unwrap();
    let group_id = g_pass.nodes.last().unwrap().id;
    sess.commit(
        &engine,
        Edit::SetNodeMeta {
            node: group_id,
            meta: Some(NodeMeta {
                name: Some("改名後グループ".into()),
                locked: true,
                role: Some(LayerRole::PassThroughGroup),
            }),
        },
        CommitMode::Step,
    )
    .unwrap();
    let p1 = engine
        .compile_snapshot(sess.current(), &shapes, Some(&p0))
        .unwrap();
    let d_meta = engine.delta(&p0, &fp_inputs, &p1, &fp_inputs).unwrap();
    assert_eq!(d_meta.outputs, vec![(OutputId(0), Area::Empty)]);

    // 通過グループ配下 2 レイヤーの offset を SetMultiParams 1 操作で同時平行移動
    let c1_id = g_pass
        .nodes
        .iter()
        .find(|n| n.meta.as_ref().and_then(|m| m.name.as_deref()) == Some("スタンプ"))
        .unwrap()
        .id;
    let c2_id = g_pass
        .nodes
        .iter()
        .find(|n| n.meta.as_ref().and_then(|m| m.name.as_deref()) == Some("手描き"))
        .unwrap()
        .id;
    sess.commit(
        &engine,
        Edit::SetMultiParams {
            updates: vec![
                NodeParamUpdate {
                    node: c1_id,
                    key: "offset".into(),
                    value: json!({ "x": 14, "y": 11 }),
                },
                NodeParamUpdate {
                    node: c2_id,
                    key: "offset".into(),
                    value: json!({ "x": 10, "y": 3 }),
                },
            ],
        },
        CommitMode::Step,
    )
    .unwrap();
    let p2 = engine
        .compile_snapshot(sess.current(), &shapes, Some(&p1))
        .unwrap();
    let mut cache = NodeCache::new(64 << 20);
    let via_session = engine
        .render_cached(
            &p2,
            &fp_inputs,
            &mut cache,
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap();
    let direct_g = sess.head().to_graph();
    let direct_plan = engine.compile(&direct_g, &shapes).unwrap();
    let via_batch = engine
        .render(&direct_plan, &raw_inputs, &NoMonitor)
        .unwrap();
    let Value::Image(a) = via_session.outputs[0].value.clone() else {
        panic!();
    };
    let Value::Image(b) = via_batch.outputs[0].value.clone() else {
        panic!();
    };
    assert_eq!(
        a.px.to_rows().unwrap(),
        b.px.to_rows().unwrap(),
        "E4 editor vs batch parity"
    );
}

/// E73-3：`Graph::sort_dfs` の決定性と循環参照拒否。
#[test]
fn e73_graph_sort_dfs_orders_branches_and_rejects_cycles() {
    let mut g = Graph::new_single();
    let b0 = NodeId(1);
    let blend = NodeId(2);
    g.next_id = 3;
    // わざと逆順に入れる
    g.nodes.push(Node {
        id: blend,
        op: "layer.blend".into(),
        v: 2,
        params: blend_params("normal", 1.0, 0, 0, "over"),
        inputs: vec![PortRef::Input { id: InputId(0) }, PortRef::Node { id: b0 }],
        seed: 2,
        enabled: true,
        meta: Some(NodeMeta {
            name: Some("レイヤー 1".into()),
            locked: false,
            role: Some(LayerRole::Pixel),
        }),
    });
    g.nodes.push(Node {
        id: b0,
        op: "image.blank".into(),
        v: 1,
        params: json!({ "width": 16, "height": 16, "format": "rgba8", "color": [0, 0, 0, 0] }),
        inputs: vec![],
        seed: 1,
        enabled: true,
        meta: None,
    });
    g.outputs[0].from = PortRef::Node { id: blend };
    g.sort_dfs().unwrap();
    let ids: Vec<NodeId> = g.nodes.iter().map(|n| n.id).collect();
    assert_eq!(ids, vec![b0, blend]);
    assert!(!g.check_structure(1000).has_errors());

    // 循環参照は BadGraph で拒否
    g.nodes[0].inputs = vec![PortRef::Node { id: blend }];
    assert!(g.sort_dfs().is_err());
}
