//! M20 段 2 受け入れテスト（docs/editing.md §20.2・§17 E64）：
//! 入力ポートごとの `Reach`（`Op::reach_for`・`Reach::Empty`）・`render_area` の多入力逆写像・
//! `delta` の多入力順写像和集合・`layer.blend` の `effect` / `param_change` と分岐 DAG / ダイヤモンドでの健全性・締まり具合。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;

use kura_engine::doc::{Graph, InputId, Node, NodeId, OutputId, PortRef};
use kura_engine::geom::{IPoint, IRect, Size};
use kura_engine::mapping::IntAffine;
use kura_engine::op::Op;
use kura_engine::ops::layer::blend::{
    Blend as LayerBlend, BlendParams, LayerBlendMode, LayerComposite,
};
use kura_engine::paint::{Blend, Brush, BrushShape, PaintAction, PaintColor, PointList, Tool};
use kura_engine::render::area::AreaRequest;
use kura_engine::render::cache::{FingerprintedInput, NodeCache};
use kura_engine::render::region::{Area, Base, PartialValue, Reach, Rects};
use kura_engine::render::view::ViewRequest;
use kura_engine::render::{Engine, InputValue};
use kura_engine::shape::{Dim, Shape};
use kura_engine::testgen::InputGen;
use kura_engine::value::PixelFormat;
use kura_engine::{Digest, NoMonitor, Value, determinism};
use kura_test_support::testing::region::{
    below, check_contains, check_region, random_area, random_dag, random_dag_edit,
};
use rand_chacha::rand_core::Rng;
use serde_json::json;

fn engine() -> Engine {
    Engine::new().unwrap()
}

fn push_node(
    g: &mut Graph,
    op: &str,
    v: u16,
    params: serde_json::Value,
    inputs: Vec<PortRef>,
    seed: u64,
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
        meta: None,
    });
    id
}

fn stroke_rgba(x: i64, y: i64, size: u8, rgba: [u8; 4]) -> PaintAction {
    PaintAction::Stroke {
        tool: Tool::Pen,
        color: Some(PaintColor::Rgba(rgba)),
        blend: Blend::Replace,
        brush: Brush {
            shape: BrushShape::Square,
            size,
        },
        pixel_perfect: false,
        frame: 0,
        points: PointList(vec![
            IPoint { x, y },
            IPoint {
                x: x + 18,
                y: y + 10,
            },
        ]),
    }
}

fn inputs_one(
    value: &Value,
) -> (
    BTreeMap<InputId, Shape>,
    BTreeMap<InputId, FingerprintedInput>,
    BTreeMap<InputId, InputValue>,
) {
    (
        BTreeMap::from([(InputId(0), value.shape())]),
        BTreeMap::from([(
            InputId(0),
            FingerprintedInput::new(value.clone(), Digest::default()).unwrap(),
        )]),
        BTreeMap::from([(
            InputId(0),
            InputValue {
                value: value.clone(),
                source: Digest::default(),
            },
        )]),
    )
}

/// E64-1：`Op::reach_for` のポート別契約と `Reach::Empty` の逆写像・順写像。
#[test]
fn blend_reach_for_all_ports_and_opacity_zero_empty() {
    let exact = |w, h, fmt| Shape::Image {
        w: Dim::Exact(w),
        h: Dim::Exact(h),
        fmt,
    };
    let at_most = |w, h, fmt| Shape::Image {
        w: Dim::AtMost(w),
        h: Dim::AtMost(h),
        fmt,
    };
    let base = exact(600, 400, PixelFormat::Rgb8);
    let top = exact(120, 90, PixelFormat::Rgba8);
    let mask = exact(200, 180, PixelFormat::Gray8);

    // 1. 通常時（マスクなし）
    let p = BlendParams {
        mode: LayerBlendMode::Normal,
        composite: LayerComposite::Over,
        opacity: 0.8,
        offset: IPoint { x: 100, y: -20 },
    };
    assert_eq!(LayerBlend::reach_for(&p, &[base, top], 0), Reach::Same);
    assert_eq!(
        LayerBlend::reach_for(&p, &[base, top], 1),
        Reach::Affine {
            m: IntAffine::translate(100, -20),
            in_size: Size { w: 120, h: 90 },
            out_size: Size { w: 600, h: 400 },
        }
    );
    assert_eq!(LayerBlend::reach_for(&p, &[base, top], 3), Reach::Global);

    // 2. 小さな確定マスク付き：top の out_size は min(base, mask) に絞られ、mask は (0,0) Affine
    assert_eq!(
        LayerBlend::reach_for(&p, &[base, top, mask], 1),
        Reach::Affine {
            m: IntAffine::translate(100, -20),
            in_size: Size { w: 120, h: 90 },
            out_size: Size { w: 200, h: 180 },
        }
    );
    assert_eq!(
        LayerBlend::reach_for(&p, &[base, top, mask], 2),
        Reach::Affine {
            m: IntAffine::translate(0, 0),
            in_size: Size { w: 200, h: 180 },
            out_size: Size { w: 600, h: 400 },
        }
    );

    // 3. opacity == 0.0：port 0 は Same、port 1・2 は Reach::Empty
    let zero_p = BlendParams { opacity: 0.0, ..p };
    assert_eq!(
        LayerBlend::reach_for(&zero_p, &[base, top, mask], 0),
        Reach::Same
    );
    assert_eq!(
        LayerBlend::reach_for(&zero_p, &[base, top, mask], 1),
        Reach::Empty
    );
    assert_eq!(
        LayerBlend::reach_for(&zero_p, &[base, top, mask], 2),
        Reach::Empty
    );
    let sample = Area::rect(0, IRect::new(10, 10, 50, 50));
    assert!(Reach::Empty.backward(&sample).is_empty());
    assert!(Reach::Empty.backward_in(&Area::All, &base).is_empty());
    assert!(Reach::Empty.forward(&sample).is_empty());
    assert!(Reach::Empty.forward_in(&Area::All, &top).is_empty());

    // 4. Dim::AtMost：top は Global へフォールバック、mask は Same（原点一致なので健全）
    let open_top = at_most(120, 90, PixelFormat::Rgba8);
    let open_mask = at_most(200, 180, PixelFormat::Gray8);
    assert_eq!(
        LayerBlend::reach_for(&p, &[base, open_top], 1),
        Reach::Global
    );
    assert_eq!(
        LayerBlend::reach_for(&p, &[base, top, open_mask], 2),
        Reach::Same
    );
}

/// E64-2：分岐 DAG・ダイヤモンド共有・多段レイヤー・負／端跨ぎオフセット・マスク付きでの
/// `render_area`（単一タイル・1×1 スポイト・跨ぎ矩形・飛び飛び 2 タイル・全体）が `render` と完全一致し、
/// `fallbacks == 0`・`rebased == 0` であること。
#[test]
fn render_area_branching_dags_and_diamonds_match_full_without_fallbacks() {
    let engine = engine();
    let base = InputGen::Noise {
        w: 600,
        h: 400,
        fmt: PixelFormat::Rgb8,
        seed: 202,
    }
    .generate()
    .unwrap();
    let (shapes, fin, plain) = inputs_one(&base);

    // 1. ダイヤモンド（メインチェーンの調整結果が base と top(blur + offset) に分岐して合流＋小マスク）＋多段合成
    let mut g = Graph::new_single();
    let exp = push_node(
        &mut g,
        "adjust.exposure",
        1,
        json!({ "ev": 0.4 }),
        vec![PortRef::Input { id: InputId(0) }],
        1,
    );
    let blur = push_node(
        &mut g,
        "filter.gaussian_blur",
        1,
        json!({ "radius": 6.0 }),
        vec![PortRef::Node { id: exp }],
        2,
    );
    let mask_blank = push_node(
        &mut g,
        "image.blank",
        1,
        json!({ "width": 320, "height": 280, "format": "gray16", "color": [180, 180, 180, 255] }),
        vec![],
        3,
    );
    let mask_paint = push_node(
        &mut g,
        "paint.actions",
        1,
        json!({ "actions": [stroke_rgba(240, 240, 12, [40, 40, 40, 255])] }),
        vec![PortRef::Node { id: mask_blank }],
        4,
    );
    let blend1 = push_node(
        &mut g,
        "layer.blend",
        1,
        json!({ "mode": "normal", "opacity": 0.65, "offset": { "x": -30, "y": 40 } }),
        vec![
            PortRef::Node { id: exp },
            PortRef::Node { id: blur },
            PortRef::Node { id: mask_paint },
        ],
        5,
    );
    let stamp = push_node(
        &mut g,
        "image.blank",
        1,
        json!({ "width": 150, "height": 140, "format": "rgba16", "color": [0, 0, 0, 0] }),
        vec![],
        6,
    );
    let stamp_paint = push_node(
        &mut g,
        "paint.actions",
        1,
        json!({ "actions": [stroke_rgba(20, 20, 10, [255, 100, 20, 220])] }),
        vec![PortRef::Node { id: stamp }],
        7,
    );
    let blend2 = push_node(
        &mut g,
        "layer.blend",
        1,
        json!({ "mode": "normal", "opacity": 0.85, "offset": { "x": 200, "y": 210 } }),
        vec![
            PortRef::Node { id: blend1 },
            PortRef::Node { id: stamp_paint },
        ],
        8,
    );
    let offscreen = push_node(
        &mut g,
        "image.blank",
        1,
        json!({ "width": 80, "height": 80, "format": "rgba8", "color": [0, 255, 0, 255] }),
        vec![],
        9,
    );
    let blend3 = push_node(
        &mut g,
        "layer.blend",
        1,
        json!({ "mode": "normal", "opacity": 1.0, "offset": { "x": 650, "y": 450 } }),
        vec![
            PortRef::Node { id: blend2 },
            PortRef::Node { id: offscreen },
        ],
        10,
    );
    g.outputs[0].from = PortRef::Node { id: blend3 };

    let plan = engine.compile(&g, &shapes).unwrap();
    let full = engine.render(&plan, &plain, &NoMonitor).unwrap();
    let want = &full.outputs[0].value;

    let mut disjoint = Rects::new();
    disjoint.push(IRect::new(5, 5, 30, 30));
    disjoint.push(IRect::new(530, 310, 40, 40));

    let areas = [
        ("左上 1 タイル", Area::rect(0, IRect::new(0, 0, 128, 128))),
        ("中央跨ぎ矩形", Area::rect(0, IRect::new(220, 220, 90, 80))),
        ("右下端 1 画素", Area::rect(0, IRect::new(599, 399, 1, 1))),
        ("飛び飛び 2 矩形", Area::frame(0, disjoint)),
        ("全体", Area::All),
    ];
    for cap in [0, 1 << 24] {
        let mut cache = NodeCache::new(cap);
        for (label, area) in &areas {
            let got = engine
                .render_area(
                    &plan,
                    &fin,
                    &mut cache,
                    &AreaRequest {
                        output: OutputId(0),
                        area: area.clone(),
                    },
                    None,
                    &NoMonitor,
                )
                .unwrap();
            assert_eq!(got.stats.fallbacks, 0, "{label} cap={cap}");
            assert_eq!(got.stats.rebased, 0, "{label} cap={cap}");
            check_region(&got.value, want, area)
                .unwrap_or_else(|m| panic!("{label} cap={cap}: {m}"));
        }
    }
}

/// E64-3：`top` や `mask` と交わらない領域・`opacity == 0` の `render_area` で、
/// `top`/`mask` 上流の重いノード（`filter.gaussian_blur` 等）が不要なタイルを計算しないこと。
#[test]
fn render_area_skips_unintersected_top_and_mask_tiles() {
    let engine = engine();
    let base = InputGen::Noise {
        w: 600,
        h: 400,
        fmt: PixelFormat::Rgb8,
        seed: 201,
    }
    .generate()
    .unwrap();
    let (shapes, fin, plain) = inputs_one(&base);

    // ケース A：top は (400, 300) に置いた 120×120 のぼかしスタンプ。タイル (0, 0) は交わらない
    {
        let mut g = Graph::new_single();
        let blank = push_node(
            &mut g,
            "image.blank",
            1,
            json!({ "width": 120, "height": 120, "format": "rgba8", "color": [200, 50, 30, 180] }),
            vec![],
            1,
        );
        let blur = push_node(
            &mut g,
            "filter.gaussian_blur",
            1,
            json!({ "radius": 12.0 }),
            vec![PortRef::Node { id: blank }],
            2,
        );
        let blend = push_node(
            &mut g,
            "layer.blend",
            1,
            json!({ "mode": "normal", "opacity": 0.8, "offset": { "x": 400, "y": 300 } }),
            vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: blur },
            ],
            3,
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        let plan = engine.compile(&g, &shapes).unwrap();
        let full = engine.render(&plan, &plain, &NoMonitor).unwrap();

        let far_rect = Area::rect(0, IRect::new(10, 10, 64, 64));
        let got = engine
            .render_area(
                &plan,
                &fin,
                &mut NodeCache::new(0),
                &AreaRequest {
                    output: OutputId(0),
                    area: far_rect.clone(),
                },
                None,
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(got.stats.fallbacks, 0);
        assert_eq!(got.stats.full_nodes, 0);
        assert_eq!(
            got.stats.drawn_tiles, 1,
            "top と交わらない領域では layer.blend の 1 タイルだけ描き、top ブランチは 0 タイル: {:?}",
            got.stats
        );
        check_region(&got.value, &full.outputs[0].value, &far_rect).unwrap();

        // 逆に交わる領域 (410, 310) では 120×120 スタンプ全体（1 タイル）が要るため top ブランチが full_nodes として評価される
        let hit_rect = Area::rect(0, IRect::new(410, 310, 40, 40));
        let hit = engine
            .render_area(
                &plan,
                &fin,
                &mut NodeCache::new(0),
                &AreaRequest {
                    output: OutputId(0),
                    area: hit_rect.clone(),
                },
                None,
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(hit.stats.fallbacks, 0);
        assert_eq!(
            hit.stats.full_nodes, 2,
            "交わる領域では top ブランチが評価される"
        );
        check_region(&hit.value, &full.outputs[0].value, &hit_rect).unwrap();
    }

    // ケース A2：複数タイル（600×600・3×3 = 9 タイル）のぼかし top に対し、1 角だけ交わる領域では top の一部タイルだけを描く
    {
        let mut g = Graph::new_single();
        let blank = push_node(
            &mut g,
            "image.blank",
            1,
            json!({ "width": 600, "height": 600, "format": "rgba8", "color": [120, 180, 40, 200] }),
            vec![],
            1,
        );
        let blur = push_node(
            &mut g,
            "filter.gaussian_blur",
            1,
            json!({ "radius": 4.0 }),
            vec![PortRef::Node { id: blank }],
            2,
        );
        let blend = push_node(
            &mut g,
            "layer.blend",
            1,
            json!({ "mode": "normal", "opacity": 0.7, "offset": { "x": 200, "y": 50 } }),
            vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: blur },
            ],
            3,
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        let plan = engine.compile(&g, &shapes).unwrap();
        let full = engine.render(&plan, &plain, &NoMonitor).unwrap();

        // 出力タイル (0, 0) は top の [0, 56)×[0, 206)（blur 1/9 タイル・blank 4/9 タイル）とだけ交わる
        let corner = Area::rect(0, IRect::new(205, 60, 20, 20));
        let got = engine
            .render_area(
                &plan,
                &fin,
                &mut NodeCache::new(0),
                &AreaRequest {
                    output: OutputId(0),
                    area: corner.clone(),
                },
                None,
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(got.stats.fallbacks, 0);
        assert_eq!(
            got.stats.full_nodes, 0,
            "top 全 9 タイルへ落ちず部分描画される"
        );
        // blend 1 枚 + blur 1 枚 + blank 4 枚 = 6 枚（全体描画なら 6 + 9 + 9 = 24 枚）
        assert_eq!(
            got.stats.drawn_tiles, 6,
            "top の交差タイル近傍だけを描いていること: {:?}",
            got.stats
        );
        check_region(&got.value, &full.outputs[0].value, &corner).unwrap();
    }

    // ケース B：全面ぼかし top ＋ 小さな 180×180 ぼかし mask。タイル (2, 1) は mask 外なので top・mask とも 0 タイル
    {
        let mut g = Graph::new_single();
        let top_blank = push_node(
            &mut g,
            "image.blank",
            1,
            json!({ "width": 600, "height": 400, "format": "rgba8", "color": [10, 200, 90, 220] }),
            vec![],
            1,
        );
        let top_blur = push_node(
            &mut g,
            "filter.gaussian_blur",
            1,
            json!({ "radius": 8.0 }),
            vec![PortRef::Node { id: top_blank }],
            2,
        );
        let mask_blank = push_node(
            &mut g,
            "image.blank",
            1,
            json!({ "width": 180, "height": 180, "format": "gray8", "color": [200, 200, 200, 255] }),
            vec![],
            3,
        );
        let mask_blur = push_node(
            &mut g,
            "filter.gaussian_blur",
            1,
            json!({ "radius": 8.0 }),
            vec![PortRef::Node { id: mask_blank }],
            4,
        );
        let blend = push_node(
            &mut g,
            "layer.blend",
            1,
            json!({ "mode": "normal", "opacity": 0.9, "offset": { "x": 0, "y": 0 } }),
            vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: top_blur },
                PortRef::Node { id: mask_blur },
            ],
            5,
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        let plan = engine.compile(&g, &shapes).unwrap();
        let full = engine.render(&plan, &plain, &NoMonitor).unwrap();

        let outside_mask = Area::rect(0, IRect::new(520, 280, 40, 40));
        let got = engine
            .render_area(
                &plan,
                &fin,
                &mut NodeCache::new(0),
                &AreaRequest {
                    output: OutputId(0),
                    area: outside_mask.clone(),
                },
                None,
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(got.stats.fallbacks, 0);
        assert_eq!(got.stats.full_nodes, 0);
        assert_eq!(
            got.stats.drawn_tiles, 1,
            "mask 外では top・mask ブランチとも 0 タイル: {:?}",
            got.stats
        );
        check_region(&got.value, &full.outputs[0].value, &outside_mask).unwrap();
    }

    // ケース C：opacity == 0.0 では全面 top・mask ブランチとも 0 タイル
    {
        let mut g = Graph::new_single();
        let top_blank = push_node(
            &mut g,
            "image.blank",
            1,
            json!({ "width": 600, "height": 400, "format": "rgba8", "color": [250, 10, 10, 255] }),
            vec![],
            1,
        );
        let top_blur = push_node(
            &mut g,
            "filter.gaussian_blur",
            1,
            json!({ "radius": 8.0 }),
            vec![PortRef::Node { id: top_blank }],
            2,
        );
        let mask_blank = push_node(
            &mut g,
            "image.blank",
            1,
            json!({ "width": 600, "height": 400, "format": "gray8", "color": [255, 255, 255, 255] }),
            vec![],
            3,
        );
        let blend = push_node(
            &mut g,
            "layer.blend",
            1,
            json!({ "mode": "normal", "opacity": 0.0, "offset": { "x": 0, "y": 0 } }),
            vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: top_blur },
                PortRef::Node { id: mask_blank },
            ],
            4,
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        let plan = engine.compile(&g, &shapes).unwrap();
        let full = engine.render(&plan, &plain, &NoMonitor).unwrap();

        let tile0 = Area::rect(0, IRect::new(10, 10, 40, 40));
        let got = engine
            .render_area(
                &plan,
                &fin,
                &mut NodeCache::new(0),
                &AreaRequest {
                    output: OutputId(0),
                    area: tile0.clone(),
                },
                None,
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(got.stats.fallbacks, 0);
        assert_eq!(got.stats.full_nodes, 0);
        assert_eq!(
            got.stats.drawn_tiles, 1,
            "opacity == 0 では top・mask ブランチとも 0 タイル: {:?}",
            got.stats
        );
        check_region(&got.value, &full.outputs[0].value, &tile0).unwrap();
    }
}

/// E64-4：一部の入力ポートが `Global` / 非 `REGION`（`image.trim_alpha`・`adjust.auto_levels`）のときの
/// `image_regional` 判定と `render_area` の健全性。
#[test]
fn render_area_with_partial_global_input_branch() {
    let engine = engine();
    let base = InputGen::Noise {
        w: 320,
        h: 280,
        fmt: PixelFormat::Rgba8,
        seed: 204,
    }
    .generate()
    .unwrap();
    let (shapes, fin, plain) = inputs_one(&base);
    let area = Area::rect(0, IRect::new(10, 10, 64, 64));

    // (a) top ブランチが image.trim_alpha（Dim::AtMost → reach_for(top) == Global → blend は全体描画へフォールバック）
    {
        let mut g = Graph::new_single();
        let top_blank = push_node(
            &mut g,
            "image.blank",
            1,
            json!({ "width": 100, "height": 100, "format": "rgba8", "color": [0, 0, 0, 0] }),
            vec![],
            1,
        );
        let top_paint = push_node(
            &mut g,
            "paint.actions",
            1,
            json!({ "actions": [stroke_rgba(15, 15, 8, [255, 0, 100, 255])] }),
            vec![PortRef::Node { id: top_blank }],
            2,
        );
        let trimmed = push_node(
            &mut g,
            "image.trim_alpha",
            1,
            json!({ "threshold": 0, "mode": "union" }),
            vec![PortRef::Node { id: top_paint }],
            3,
        );
        let blend = push_node(
            &mut g,
            "layer.blend",
            1,
            json!({ "mode": "normal", "opacity": 0.9, "offset": { "x": 10, "y": 10 } }),
            vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: trimmed },
            ],
            4,
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        let plan = engine.compile(&g, &shapes).unwrap();
        let full = engine.render(&plan, &plain, &NoMonitor).unwrap();
        let got = engine
            .render_area(
                &plan,
                &fin,
                &mut NodeCache::new(0),
                &AreaRequest {
                    output: OutputId(0),
                    area: area.clone(),
                },
                None,
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(got.stats.fallbacks, 0);
        assert_eq!(
            got.stats.region_nodes, 0,
            "AtMost top は blend を全体描画へ落とす"
        );
        check_region(&got.value, &full.outputs[0].value, &area).unwrap();
    }

    // (b) top ブランチに adjust.auto_levels（非 REGION だが Dim::Exact → blend と base 側は局所のまま）
    {
        let mut g = Graph::new_single();
        let spine_exp = push_node(
            &mut g,
            "adjust.exposure",
            1,
            json!({ "ev": 0.2 }),
            vec![PortRef::Input { id: InputId(0) }],
            1,
        );
        let top_blank = push_node(
            &mut g,
            "image.blank",
            1,
            json!({ "width": 80, "height": 80, "format": "rgba8", "color": [80, 120, 200, 200] }),
            vec![],
            2,
        );
        let auto = push_node(
            &mut g,
            "adjust.auto_levels",
            1,
            json!({ "clip": 0.01, "perChannel": false }),
            vec![PortRef::Node { id: top_blank }],
            3,
        );
        let blend = push_node(
            &mut g,
            "layer.blend",
            1,
            json!({ "mode": "normal", "opacity": 0.7, "offset": { "x": 10, "y": 10 } }),
            vec![PortRef::Node { id: spine_exp }, PortRef::Node { id: auto }],
            4,
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        let plan = engine.compile(&g, &shapes).unwrap();
        let full = engine.render(&plan, &plain, &NoMonitor).unwrap();
        let got = engine
            .render_area(
                &plan,
                &fin,
                &mut NodeCache::new(0),
                &AreaRequest {
                    output: OutputId(0),
                    area: area.clone(),
                },
                None,
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(got.stats.fallbacks, 0);
        assert!(
            got.stats.region_nodes >= 2,
            "blend と spine_exp は局所のまま: {:?}",
            got.stats
        );
        check_region(&got.value, &full.outputs[0].value, &area).unwrap();
    }

    // (c) mask ブランチが image.trim_alpha（Dim::AtMost Gray8 → reach_for(mask) == Same → blend は局所のまま）
    {
        let mut g = Graph::new_single();
        let top_blank = push_node(
            &mut g,
            "image.blank",
            1,
            json!({ "width": 320, "height": 280, "format": "rgba8", "color": [20, 200, 120, 220] }),
            vec![],
            1,
        );
        let mask_blank = push_node(
            &mut g,
            "image.blank",
            1,
            json!({ "width": 120, "height": 120, "format": "gray8", "color": [180, 180, 180, 255] }),
            vec![],
            2,
        );
        let mask_trim = push_node(
            &mut g,
            "image.trim_alpha",
            1,
            json!({ "threshold": 0, "mode": "union" }),
            vec![PortRef::Node { id: mask_blank }],
            3,
        );
        let blend = push_node(
            &mut g,
            "layer.blend",
            1,
            json!({ "mode": "normal", "opacity": 0.8, "offset": { "x": 0, "y": 0 } }),
            vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: top_blank },
                PortRef::Node { id: mask_trim },
            ],
            4,
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        let plan = engine.compile(&g, &shapes).unwrap();
        let full = engine.render(&plan, &plain, &NoMonitor).unwrap();
        let got = engine
            .render_area(
                &plan,
                &fin,
                &mut NodeCache::new(0),
                &AreaRequest {
                    output: OutputId(0),
                    area: area.clone(),
                },
                None,
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(got.stats.fallbacks, 0);
        assert!(
            got.stats.region_nodes >= 1,
            "AtMost mask でも blend は局所: {:?}",
            got.stats
        );
        check_region(&got.value, &full.outputs[0].value, &area).unwrap();
    }
}

/// E64-5：多入力 `Engine::delta` の健全性と締まり具合（`top`/`mask`/`base` 局所編集・
/// `opacity`/`offset`/`enabled` 変更・形式変化・`Indexed8` パレット変化・複合の編集操作・継ぎはぎ一致）。
#[test]
fn delta_multi_input_sound_and_tight_for_branch_edits() {
    let engine = engine();
    let base = InputGen::Noise {
        w: 600,
        h: 400,
        fmt: PixelFormat::Rgba8,
        seed: 205,
    }
    .generate()
    .unwrap();
    let (shapes, fin, plain) = inputs_one(&base);

    let build = |base_actions: Vec<PaintAction>,
                 top_actions: Vec<PaintAction>,
                 mask_actions: Vec<PaintAction>,
                 opacity: f64,
                 offset: IPoint,
                 blend_enabled: bool| {
        let mut g = Graph::new_single();
        let b_paint = push_node(
            &mut g,
            "paint.actions",
            1,
            json!({ "actions": base_actions }),
            vec![PortRef::Input { id: InputId(0) }],
            1,
        );
        // メインチェーンに局所ノードを 1 段挟み、blend を外した側でも継ぎはぎ（reused_tiles > 0）を検証
        let b_exp = push_node(
            &mut g,
            "adjust.exposure",
            1,
            json!({ "ev": 0.1 }),
            vec![PortRef::Node { id: b_paint }],
            2,
        );
        let top_blank = push_node(
            &mut g,
            "image.blank",
            1,
            json!({ "width": 120, "height": 100, "format": "rgba8", "color": [40, 80, 120, 200] }),
            vec![],
            3,
        );
        let top_paint = push_node(
            &mut g,
            "paint.actions",
            1,
            json!({ "actions": top_actions }),
            vec![PortRef::Node { id: top_blank }],
            4,
        );
        let mask_blank = push_node(
            &mut g,
            "image.blank",
            1,
            json!({ "width": 600, "height": 400, "format": "gray8", "color": [255, 255, 255, 255] }),
            vec![],
            5,
        );
        let mask_paint = push_node(
            &mut g,
            "paint.actions",
            1,
            json!({ "actions": mask_actions }),
            vec![PortRef::Node { id: mask_blank }],
            6,
        );
        let blend = push_node(
            &mut g,
            "layer.blend",
            1,
            json!({ "mode": "normal", "opacity": opacity, "offset": offset }),
            vec![
                PortRef::Node { id: b_exp },
                PortRef::Node { id: top_paint },
                PortRef::Node { id: mask_paint },
            ],
            7,
        );
        g.nodes.iter_mut().find(|n| n.id == blend).unwrap().enabled = blend_enabled;
        g.outputs[0].from = PortRef::Node { id: blend };
        g
    };

    let check_pair =
        |what: &str, a: &Graph, b: &Graph, expect_tight: bool, outside_pt: Option<(i64, i64)>| {
            let pa = engine.compile(a, &shapes).unwrap();
            let pb = engine.compile(b, &shapes).unwrap();
            let va = engine.render(&pa, &plain, &NoMonitor).unwrap().outputs[0]
                .value
                .clone();
            let vb = engine.render(&pb, &plain, &NoMonitor).unwrap().outputs[0]
                .value
                .clone();
            let delta = engine.delta(&pa, &fin, &pb, &fin).unwrap();
            let area = &delta.outputs[0].1;
            check_contains(&va, &vb, area).unwrap_or_else(|m| panic!("{what}: {m}\n推論 {area:?}"));
            if expect_tight {
                assert!(!area.is_all(), "{what}: 局所編集が Area::All に落ちた");
            }
            if let Some((ox, oy)) = outside_pt {
                assert!(
                    !area.contains_pixel(0, ox, oy),
                    "{what}: 無関係画素 ({ox}, {oy}) を含んだ: {area:?}"
                );
            }
            let prev = PartialValue::full(va);
            let got = engine
                .render_area(
                    &pb,
                    &fin,
                    &mut NodeCache::new(1 << 24),
                    &AreaRequest {
                        output: OutputId(0),
                        area: Area::All,
                    },
                    Some(&Base {
                        value: &prev,
                        changed: area,
                    }),
                    &NoMonitor,
                )
                .unwrap();
            assert_eq!(got.stats.fallbacks, 0, "{what}");
            assert_eq!(got.stats.rebased, 0, "{what}");
            check_region(&got.value, &vb, &Area::All).unwrap_or_else(|m| panic!("{what}: {m}"));
            if expect_tight {
                assert!(got.stats.reused_tiles > 0, "{what}: タイル再利用なし");
            }
            // render_view の増分経路でも完全一致
            let mut vcache = NodeCache::new(1 << 24);
            let vreq = ViewRequest::whole(OutputId(0), None);
            let v1 = engine
                .render_view(&pa, &fin, &mut vcache, &vreq, None, &NoMonitor)
                .unwrap();
            let v2 = engine
                .render_view(&pb, &fin, &mut vcache, &vreq, Some(&v1.view), &NoMonitor)
                .unwrap();
            assert_eq!(v2.area.fallbacks, 0, "{what} view");
            assert_eq!(v2.area.rebased, 0, "{what} view");
            check_region(v2.view.value(), &vb, &Area::All)
                .unwrap_or_else(|m| panic!("{what} view: {m}"));
            area.clone()
        };

    let g0 = build(
        vec![],
        vec![],
        vec![],
        0.75,
        IPoint { x: 350, y: 260 },
        true,
    );

    // 1. top ブランチの局所ブラシ塗り：offset (350, 260) 側だけ変わり、(10, 10) は含まない
    let g_top = build(
        vec![],
        vec![stroke_rgba(10, 10, 5, [255, 0, 0, 255])],
        vec![],
        0.75,
        IPoint { x: 350, y: 260 },
        true,
    );
    check_pair(
        "top ブランチの局所ブラシ塗り",
        &g0,
        &g_top,
        true,
        Some((10, 10)),
    );

    // 2. mask ブランチの局所ブラシ塗り（(360, 270) に描く）：(10, 10) は含まない
    let g_mask = build(
        vec![],
        vec![],
        vec![stroke_rgba(360, 270, 5, [0, 0, 0, 255])],
        0.75,
        IPoint { x: 350, y: 260 },
        true,
    );
    check_pair(
        "mask ブランチの局所ブラシ塗り",
        &g0,
        &g_mask,
        true,
        Some((10, 10)),
    );

    // 3. base メインチェーンの局所ブラシ塗り（(20, 20) に描く）：(500, 350) は含まない
    let g_base = build(
        vec![stroke_rgba(20, 20, 5, [0, 255, 0, 255])],
        vec![],
        vec![],
        0.75,
        IPoint { x: 350, y: 260 },
        true,
    );
    check_pair(
        "base メインチェーンの局所ブラシ塗り",
        &g0,
        &g_base,
        true,
        Some((500, 350)),
    );

    // 4. opacity 変更：top の配置矩形 [350, 470)×[260, 360) のみ、(10, 10) は含まない
    let g_op = build(vec![], vec![], vec![], 0.3, IPoint { x: 350, y: 260 }, true);
    check_pair("opacity 変更", &g0, &g_op, true, Some((10, 10)));

    // 5. offset 移動：(10, 10) -> (420, 270) は旧矩形 ∪ 新矩形、中間の (280, 150) は含まない
    let g_off_a = build(vec![], vec![], vec![], 0.8, IPoint { x: 10, y: 10 }, true);
    let g_off_b = build(vec![], vec![], vec![], 0.8, IPoint { x: 420, y: 270 }, true);
    check_pair("offset 移動", &g_off_a, &g_off_b, true, Some((280, 150)));

    // 6. enabled 切替（同一形式）：top の配置矩形のみ、(10, 10) は含まない
    let g_dis = build(
        vec![],
        vec![],
        vec![],
        0.75,
        IPoint { x: 350, y: 260 },
        false,
    );
    check_pair("enabled true->false", &g0, &g_dis, true, Some((10, 10)));
    check_pair("enabled false->true", &g_dis, &g0, true, Some((10, 10)));

    // 7. opacity == 0.0 で top を塗っても delta は Empty
    let g_zero_a = build(vec![], vec![], vec![], 0.0, IPoint { x: 350, y: 260 }, true);
    let g_zero_b = build(
        vec![],
        vec![stroke_rgba(10, 10, 5, [255, 0, 0, 255])],
        vec![],
        0.0,
        IPoint { x: 350, y: 260 },
        true,
    );
    let empty_area = check_pair(
        "opacity=0 で top 編集",
        &g_zero_a,
        &g_zero_b,
        true,
        Some((360, 270)),
    );
    assert!(empty_area.is_empty(), "opacity=0 は空: {empty_area:?}");

    // 8. 複合の編集操作：offset 移動＋opacity=0＋top ブラシ塗りを 1 操作で同時に変えても健全
    let g_combo = build(
        vec![],
        vec![stroke_rgba(15, 15, 7, [255, 255, 0, 255])],
        vec![],
        0.0,
        IPoint { x: 10, y: 10 },
        true,
    );
    check_pair(
        "複合の編集操作（offset+opacity=0+topブラシ）",
        &g0,
        &g_combo,
        true,
        Some((20, 20)),
    );

    // 9. enabled 切替で出力形式が変わる場合（Gray8 base + Rgba8 top → Rgb8 <-> Gray8）：Area::All
    let gray_base = InputGen::Noise {
        w: 120,
        h: 100,
        fmt: PixelFormat::Gray8,
        seed: 206,
    }
    .generate()
    .unwrap();
    let (g_shapes, g_fin, g_plain) = inputs_one(&gray_base);
    let make_fmt_doc = |enabled: bool| {
        let mut g = Graph::new_single();
        let top = push_node(
            &mut g,
            "image.blank",
            1,
            json!({ "width": 40, "height": 40, "format": "rgba8", "color": [200, 10, 50, 200] }),
            vec![],
            1,
        );
        let blend = push_node(
            &mut g,
            "layer.blend",
            1,
            json!({ "mode": "normal", "opacity": 0.5, "offset": { "x": 10, "y": 10 } }),
            vec![PortRef::Input { id: InputId(0) }, PortRef::Node { id: top }],
            2,
        );
        g.nodes.iter_mut().find(|n| n.id == blend).unwrap().enabled = enabled;
        g.outputs[0].from = PortRef::Node { id: blend };
        g
    };
    let pa = engine.compile(&make_fmt_doc(true), &g_shapes).unwrap();
    let pb = engine.compile(&make_fmt_doc(false), &g_shapes).unwrap();
    let d_fmt = engine.delta(&pa, &g_fin, &pb, &g_fin).unwrap();
    assert!(
        d_fmt.outputs[0].1.is_all(),
        "形式変化は Area::All: {:?}",
        d_fmt.outputs[0].1
    );
    let va = engine.render(&pa, &g_plain, &NoMonitor).unwrap().outputs[0]
        .value
        .clone();
    let vb = engine.render(&pb, &g_plain, &NoMonitor).unwrap().outputs[0]
        .value
        .clone();
    check_contains(&va, &vb, &d_fmt.outputs[0].1).unwrap();

    // 10. Indexed8 top のパレット変更：opacity > 0 は保守的に Area::All、opacity == 0 は Area::Empty
    let make_idx_doc = |opacity: f64, color: [u8; 4]| {
        let mut g = Graph::new_single();
        let top_blank = push_node(
            &mut g,
            "image.blank",
            1,
            json!({ "width": 60, "height": 60, "format": "rgba8", "color": [10, 20, 30, 255] }),
            vec![],
            1,
        );
        let top_idx = push_node(
            &mut g,
            "image.convert",
            1,
            json!({ "format": "indexed8", "colors": 4, "dither": "none", "matte": [0, 0, 0] }),
            vec![PortRef::Node { id: top_blank }],
            2,
        );
        let top_pal = push_node(
            &mut g,
            "palette.replace",
            1,
            json!({ "entries": [{ "index": 0, "color": color }] }),
            vec![PortRef::Node { id: top_idx }],
            3,
        );
        let blend = push_node(
            &mut g,
            "layer.blend",
            1,
            json!({ "mode": "normal", "opacity": opacity, "offset": { "x": 100, "y": 100 } }),
            vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: top_pal },
            ],
            4,
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        g
    };
    let idx_a = engine
        .compile(&make_idx_doc(0.8, [255, 0, 0, 255]), &shapes)
        .unwrap();
    let idx_b = engine
        .compile(&make_idx_doc(0.8, [0, 255, 0, 255]), &shapes)
        .unwrap();
    let d_idx = engine.delta(&idx_a, &fin, &idx_b, &fin).unwrap();
    assert!(d_idx.outputs[0].1.is_all());

    let idx_z_a = engine
        .compile(&make_idx_doc(0.0, [255, 0, 0, 255]), &shapes)
        .unwrap();
    let idx_z_b = engine
        .compile(&make_idx_doc(0.0, [0, 255, 0, 255]), &shapes)
        .unwrap();
    let d_idx_z = engine.delta(&idx_z_a, &fin, &idx_z_b, &fin).unwrap();
    assert!(d_idx_z.outputs[0].1.is_empty());
    let vz_a = engine.render(&idx_z_a, &plain, &NoMonitor).unwrap().outputs[0]
        .value
        .clone();
    let vz_b = engine.render(&idx_z_b, &plain, &NoMonitor).unwrap().outputs[0]
        .value
        .clone();
    check_contains(&vz_a, &vz_b, &d_idx_z.outputs[0].1).unwrap();

    // 11. top や mask の image.blank サイズが 200×200 → 50×50 に縮小したとき、消えた [50, 200) 領域も delta が必ず覆う
    let make_sized_doc = |top_size: u32, mask_size: u32| {
        let mut g = Graph::new_single();
        let top = push_node(
            &mut g,
            "image.blank",
            1,
            json!({ "width": top_size, "height": top_size, "format": "rgba8", "color": [220, 40, 20, 220] }),
            vec![],
            1,
        );
        let mask = push_node(
            &mut g,
            "image.blank",
            1,
            json!({ "width": mask_size, "height": mask_size, "format": "gray8", "color": [255, 255, 255, 255] }),
            vec![],
            2,
        );
        let blend = push_node(
            &mut g,
            "layer.blend",
            1,
            json!({ "mode": "normal", "opacity": 0.9, "offset": { "x": 0, "y": 0 } }),
            vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: top },
                PortRef::Node { id: mask },
            ],
            3,
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        g
    };
    for (label, g_before, g_after) in [
        (
            "top サイズ縮小 200→50",
            make_sized_doc(200, 200),
            make_sized_doc(50, 200),
        ),
        (
            "mask サイズ縮小 200→50",
            make_sized_doc(200, 200),
            make_sized_doc(200, 50),
        ),
    ] {
        let pa = engine.compile(&g_before, &shapes).unwrap();
        let pb = engine.compile(&g_after, &shapes).unwrap();
        let va = engine.render(&pa, &plain, &NoMonitor).unwrap().outputs[0]
            .value
            .clone();
        let vb = engine.render(&pb, &plain, &NoMonitor).unwrap().outputs[0]
            .value
            .clone();
        let d = engine.delta(&pa, &fin, &pb, &fin).unwrap();
        let area = &d.outputs[0].1;
        assert!(
            area.contains_pixel(0, 120, 120),
            "{label}: 消えた [50, 200) 領域を覆うこと: {area:?}"
        );
        check_contains(&va, &vb, area).unwrap_or_else(|m| panic!("{label}: {m}"));
        let prev = PartialValue::full(va);
        let patched = engine
            .render_area(
                &pb,
                &fin,
                &mut NodeCache::new(1 << 24),
                &AreaRequest {
                    output: OutputId(0),
                    area: Area::All,
                },
                Some(&Base {
                    value: &prev,
                    changed: area,
                }),
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(patched.stats.fallbacks, 0, "{label}");
        assert_eq!(patched.stats.rebased, 0, "{label}");
        check_region(&patched.value, &vb, &Area::All).unwrap_or_else(|m| panic!("{label}: {m}"));
    }
}

/// E64-6：ランダム分岐 DAG（ダイヤモンド共有・任意マスク含む）での `render_area` と `Engine::delta` の網羅確認。
#[test]
fn random_branching_dags_region_and_delta_sound() {
    let engine = engine();
    let mut r = determinism::rng(6406);
    let (mut area_checks, mut delta_checks, mut partial_deltas) = (0, 0, 0);
    for case in 0..30 {
        let fmt = [
            PixelFormat::Rgba8,
            PixelFormat::Rgb8,
            PixelFormat::Gray8,
            PixelFormat::Rgba16,
            PixelFormat::Indexed8,
        ][below(&mut r, 5) as usize];
        let w = [64u32, 257, 340][below(&mut r, 3) as usize];
        let h = [64u32, 257, 290][below(&mut r, 3) as usize];
        let input = InputGen::Noise {
            w,
            h,
            fmt,
            seed: r.next_u64(),
        }
        .generate()
        .unwrap();
        let (shapes, fin, plain) = inputs_one(&input);
        let mut g = random_dag(&engine, &mut r, &input.shape(), 2, case % 3 == 0);
        let Ok(mut plan) = engine.compile(&g, &shapes) else {
            continue;
        };
        let Ok(full) = engine.render(&plan, &plain, &NoMonitor) else {
            continue;
        };
        let mut before = full.outputs[0].value.clone();
        let mut cache = NodeCache::new(1 << 24);
        for _ in 0..2 {
            let area = random_area(&mut r, &before);
            let got = engine
                .render_area(
                    &plan,
                    &fin,
                    &mut cache,
                    &AreaRequest {
                        output: OutputId(0),
                        area: area.clone(),
                    },
                    None,
                    &NoMonitor,
                )
                .unwrap();
            assert_eq!(got.stats.fallbacks, 0, "DAG {case}");
            check_region(&got.value, &before, &area).unwrap();
            area_checks += 1;
        }
        for _ in 0..3 {
            let Some((next, _)) = random_dag_edit(&engine, &mut r, &g, &input.shape()) else {
                break;
            };
            let Ok(next_plan) = engine.compile(&next, &shapes) else {
                break;
            };
            let Ok(after_r) = engine.render(&next_plan, &plain, &NoMonitor) else {
                break;
            };
            let after = after_r.outputs[0].value.clone();
            let d = engine.delta(&plan, &fin, &next_plan, &fin).unwrap();
            check_contains(&before, &after, &d.outputs[0].1).unwrap();
            if !d.outputs[0].1.is_all() {
                partial_deltas += 1;
            }
            delta_checks += 1;
            (g, plan, before) = (next, next_plan, after);
        }
    }
    assert!(
        area_checks >= 50 && delta_checks >= 60 && partial_deltas >= 20,
        "{area_checks} {delta_checks} {partial_deltas}"
    );
}
