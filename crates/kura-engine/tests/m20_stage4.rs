//! M20 段 4 受け入れテスト（docs/editing.md §20.4・§17 E66）：
//! - `NodeCache` の合流先非編集側入力ピン保持（上のブランチ編集中に下層メインチェーンを再計算しない・レベル 0 での容量安全弁・ダイヤモンドの正確な `affected` 判定）
//! - DAG の決定的 DFS トポロジ順正規化（幅優先入力でも `compile`/`compile_snapshot`/`plan_level` の `estimate.peak` が $O(1)$ に収まる）
//! - 疎な全ゼロ `image.blank` の出力バイト数 0 見積もり（`Op::output_bytes`）

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;

use kura_engine::budget::{MemoryBudget, default_reserved};
use kura_engine::doc::{Graph, InputId, Node, NodeId, OutputId, PortRef};
use kura_engine::geom::{IPoint, IRect};
use kura_engine::paint::{
    Blend, Brush, BrushShape, Connectivity, PaintAction, PaintColor, PointList, Tool,
};
use kura_engine::render::Engine;
use kura_engine::render::cache::{FingerprintedInput, NodeCache, RenderOptions};
use kura_engine::render::estimate::{CacheLease, EstimateSpec, Source};
use kura_engine::render::region::Area;
use kura_engine::render::view::ViewRequest;
use kura_engine::session::{EditSession, HistoryLimits};
use kura_engine::shape::{Dim, Shape};
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster};
use kura_engine::{Digest, NoMonitor, Value};
use serde_json::json;

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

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

fn make_image(w: u32, h: u32, fmt: PixelFormat, seed: u8) -> Value {
    let px = Raster::from_tile_fn(w, h, fmt, None, &NoMonitor, |r, out| {
        let bpp = fmt.bytes_per_pixel();
        for dy in 0..r.h {
            let y = (r.y + i64::from(dy)) as u32;
            for dx in 0..r.w {
                let x = (r.x + i64::from(dx)) as u32;
                let off = (dy * r.w + dx) as usize * bpp;
                let rv = ((x * 255 / w.max(1)) as u8).wrapping_add(seed);
                let gv = ((y * 255 / h.max(1)) as u8).wrapping_add(seed.wrapping_mul(3));
                let bv = (((x + y) * 127 / (w + h).max(1)) as u8).wrapping_add(seed);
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

fn stroke(pts: &[(i64, i64)], size: u8, rgba: [u8; 4]) -> PaintAction {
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
        points: PointList(pts.iter().map(|&(x, y)| IPoint { x, y }).collect()),
    }
}

fn fin_one(v: &Value) -> BTreeMap<InputId, FingerprintedInput> {
    BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(v.clone(), Digest([1; 32])).unwrap(),
    )])
}

/// `layers` 層の分岐レイヤー文書を作る（`Input(0)` のメインチェーンに、各層 `blank -> exposure -> layer.blend` を追加する）。
/// 返り値は `(graph, 各層の branch_op ID, 各層の blend ID)`。
/// `breadth_first == true` のときは全枝を先に並べて最後に全 `blend` を並べる幅優先順にする。
fn build_layered_dag(
    w: u32,
    h: u32,
    layers: usize,
    top_ev: f64,
    breadth_first: bool,
) -> (Graph, Vec<NodeId>, Vec<NodeId>) {
    let mut g = Graph::new_single();
    let mut branch_ops = Vec::with_capacity(layers);
    let mut blends = Vec::with_capacity(layers);
    if !breadth_first {
        let mut spine = PortRef::Input { id: InputId(0) };
        for i in 0..layers {
            let color = [
                ((i * 23 + 30) & 0xff) as u8,
                ((i * 41 + 60) & 0xff) as u8,
                ((i * 17 + 90) & 0xff) as u8,
                160,
            ];
            let blank = push_node(
                &mut g,
                "image.blank",
                1,
                json!({"width": w, "height": h, "format": "rgba8", "color": color}),
                vec![],
                (i as u64) * 10 + 1,
            );
            let ev = if i + 1 == layers {
                top_ev
            } else {
                0.05 * (i as f64 + 1.0)
            };
            let op = push_node(
                &mut g,
                "adjust.exposure",
                1,
                json!({"ev": ev}),
                vec![PortRef::Node { id: blank }],
                (i as u64) * 10 + 2,
            );
            let blend = push_node(
                &mut g,
                "layer.blend",
                1,
                json!({"mode": "normal", "opacity": 0.4, "offset": {"x": 0, "y": 0}}),
                vec![spine, PortRef::Node { id: op }],
                (i as u64) * 10 + 3,
            );
            branch_ops.push(op);
            blends.push(blend);
            spine = PortRef::Node { id: blend };
        }
        g.outputs[0].from = spine;
    } else {
        // 幅優先順：先にすべてのブランチ（blank → exposure）を並べ、あとから blend を直列に並べる
        for i in 0..layers {
            let color = [
                ((i * 23 + 30) & 0xff) as u8,
                ((i * 41 + 60) & 0xff) as u8,
                ((i * 17 + 90) & 0xff) as u8,
                160,
            ];
            let blank = push_node(
                &mut g,
                "image.blank",
                1,
                json!({"width": w, "height": h, "format": "rgba8", "color": color}),
                vec![],
                (i as u64) * 10 + 1,
            );
            let ev = if i + 1 == layers {
                top_ev
            } else {
                0.05 * (i as f64 + 1.0)
            };
            let op = push_node(
                &mut g,
                "adjust.exposure",
                1,
                json!({"ev": ev}),
                vec![PortRef::Node { id: blank }],
                (i as u64) * 10 + 2,
            );
            branch_ops.push(op);
        }
        let mut spine = PortRef::Input { id: InputId(0) };
        for (i, &op) in branch_ops.iter().enumerate() {
            let blend = push_node(
                &mut g,
                "layer.blend",
                1,
                json!({"mode": "normal", "opacity": 0.4, "offset": {"x": 0, "y": 0}}),
                vec![spine, PortRef::Node { id: op }],
                (i as u64) * 10 + 3,
            );
            blends.push(blend);
            spine = PortRef::Node { id: blend };
        }
        g.outputs[0].from = spine;
    }
    (g, branch_ops, blends)
}

/// E66-1：10 レイヤー・20 レイヤー DAG で最上段のブランチのノードを `focus` にして連続編集したとき、
/// タイトなキャッシュ容量でも合流先の下側メインチェーン合成結果（`spine_{L-1}`）がピン保持されて、
/// 下層レイヤー（1..L-1）の再計算が 0 回（キャッシュヒット）になること（レベル 2 とレベル 0 の両方）。
#[test]
fn e66_focus_pins_keep_spine_merge_input_and_avoid_lower_recompute() {
    let engine = engine();
    let bg = make_image(512, 384, PixelFormat::Rgba8, 7);
    let shapes = BTreeMap::from([(InputId(0), bg.shape())]);
    let inputs = fin_one(&bg);

    for layers in [10usize, 20usize] {
        // (a) レベル 2 プレビュー（128×96 RGBA8 ≒ 48 KiB／枚）：上限を 8 枚分（全 20 層分より遥かに小さい）に絞る
        let (g0, ops0, blends0) = build_layered_dag(512, 384, layers, 0.1, false);
        let focus_op = ops0[layers - 1];
        let spine_below = blends0[layers - 2];
        let p0 = engine.compile(&g0, &shapes).unwrap();
        let lp0 = engine.plan_level(&p0, 2).unwrap();
        assert_eq!(lp0.fallback, None);
        let one_lv2 = lp0.plan.node_shape(spine_below).unwrap().value_bytes();
        let mut cache_lv2 = NodeCache::new(one_lv2 * 8);

        let r0 = engine
            .render_cached(
                &lp0.plan,
                &inputs,
                &mut cache_lv2,
                &RenderOptions {
                    focus: Some(focus_op),
                    ..Default::default()
                },
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(r0.outputs.len(), 1);
        let fps0 = engine.fingerprints(&lp0.plan, &inputs).unwrap();
        let spine_fp = fps0.nodes[&spine_below];
        assert!(
            cache_lv2.pins().contains(&spine_fp),
            "layers={layers} lv2: 合流先の下側メインチェーン {spine_below:?} が focus ピンに含まれること"
        );
        assert!(
            cache_lv2.contains(&spine_fp),
            "layers={layers} lv2: 合流先の下側メインチェーンがキャッシュに残っていること"
        );

        // 最上段のブランチの ev を連続で 4 回ドラッグ：毎回下層は 0 回再計算（misses == 2：top_op と top_blend のみ）
        for step in 1..=4 {
            let (gk, _, _) = build_layered_dag(512, 384, layers, 0.1 + 0.15 * step as f64, false);
            let pk = engine.compile(&gk, &shapes).unwrap();
            let lpk = engine.plan_level(&pk, 2).unwrap();
            let rk = engine
                .render_cached(
                    &lpk.plan,
                    &inputs,
                    &mut cache_lv2,
                    &RenderOptions {
                        focus: Some(focus_op),
                        ..Default::default()
                    },
                    &NoMonitor,
                )
                .unwrap();
            assert_eq!(
                rk.stats.misses, 2,
                "layers={layers} step={step}: 最上段のブランチ op と blend の 2 ノードだけ描く（下層 0 再計算）"
            );
            assert!(
                rk.stats.hits >= 2,
                "layers={layers} step={step}: メインチェーンと最上段 blank がキャッシュヒット"
            );
        }

        // (b) レベル 0（等倍 512×384 RGBA8 = 768 KiB／枚）：render_view 経路でもタイト容量（6 枚分）で下層 0 再計算
        let one_lv0 = p0.node_shape(spine_below).unwrap().value_bytes();
        let mut cache_lv0 = NodeCache::new(one_lv0 * 6);
        let req = ViewRequest::whole(OutputId(0), Some(focus_op));
        let v0 = engine
            .render_view(&p0, &inputs, &mut cache_lv0, &req, None, &NoMonitor)
            .unwrap();
        let fps_full = engine.fingerprints(&p0, &inputs).unwrap();
        let spine_fp0 = fps_full.nodes[&spine_below];
        assert!(
            cache_lv0.pins().contains(&spine_fp0),
            "layers={layers} lv0: 合流先の下側メインチェーンがレベル 0 でもピン保持されること"
        );
        let mut prev_view = v0.view;
        for step in 1..=3 {
            let (gk, _, _) = build_layered_dag(512, 384, layers, 0.2 + 0.2 * step as f64, false);
            let pk = engine.compile(&gk, &shapes).unwrap();
            let vk = engine
                .render_view(
                    &pk,
                    &inputs,
                    &mut cache_lv0,
                    &req,
                    Some(&prev_view),
                    &NoMonitor,
                )
                .unwrap();
            assert_eq!(
                vk.stats.misses, 2,
                "layers={layers} lv0 step={step}: render_view で下層は 0 回再計算（top_op と top_blend のみ）"
            );
            prev_view = vk.view;
        }
    }
}

/// E66-2：レベル 0 の小容量キャッシュで多段合流点（中段を `focus`）があるとき、
/// `focus` に最も近い合流点のメインチェーン（最重要）を優先ピンし、追加ピンは上限割合（50%）を超えない安全弁で止まるため、
/// キャッシュ破綻や `admit_cached` の `Limit` 失敗を起こさないこと。
#[test]
fn e66_level0_pin_budget_guard_prioritizes_closest_merge_without_overflow() {
    let engine = engine();
    let bg = make_image(512, 512, PixelFormat::Rgba8, 19); // 1 枚 = 1 MiB
    let shapes = BTreeMap::from([(InputId(0), bg.shape())]);
    let inputs = fin_one(&bg);

    // 16 レイヤーの中段（layer 8 のブランチ）を focus にすると、下流に 9 個の合流点（blend_7..blend_15）が並ぶ
    let (g, ops, blends) = build_layered_dag(512, 512, 16, 0.2, false);
    let focus_op = ops[7]; // layer 8 のブランチ
    let closest_spine = blends[6]; // layer 8 の直下のメインチェーン（距離 1・最優先）
    let plan = engine.compile(&g, &shapes).unwrap();
    let one = plan.node_shape(closest_spine).unwrap().value_bytes(); // 1 MiB
    assert_eq!(one, MIB);

    // 上限 8 MiB（レベル 0 の追加ピン安全弁 50% = 4 MiB）：
    // core（focus の blank 入力 1 MiB + focus 出力 1 MiB = 2 MiB）＋ closest_spine（1 MiB）＋ 次 1 枚（1 MiB）= 4 MiB で止まる
    let cap = 8 * one;
    let mut cache = NodeCache::new(cap);
    let req = ViewRequest::whole(OutputId(0), Some(focus_op));
    let _ = engine
        .render_view(&plan, &inputs, &mut cache, &req, None, &NoMonitor)
        .unwrap();

    let fps = engine.fingerprints(&plan, &inputs).unwrap();
    assert!(
        cache.pins().contains(&fps.nodes[&closest_spine]),
        "最優先の直下メインチェーン（距離 1）は必ずピンされること"
    );
    assert!(
        cache.pinned_bytes() <= cap / 2,
        "レベル 0 の追加ピン安全弁により pinned_bytes ({}) <= cap/2 ({}) に収まること",
        cache.pinned_bytes(),
        cap / 2
    );
    // 残りの非ピン枠が確保されているので、タイトな予算の admit_cached も Limit にならず通る
    let budget = MemoryBudget::new(16 * MIB);
    let mut lease = CacheLease::open(&budget, &mut cache, 0).unwrap();
    let spec = EstimateSpec::new(1).all_inputs(&plan, Source::Held);
    engine
        .admit_cached(&plan, &spec, &inputs, &mut cache, &mut lease)
        .expect("ピン安全弁のおかげで admit_cached が Limit にならないこと");
}

/// E66-3：ダイヤモンドグラフ `blend(exp, auto_levels(exp), mask)` での `affected_by_focus` ピン正確性。
/// - `focus = auto_levels` のとき、`exp`（port 0）と `mask`（port 2）はどちらも不変側なので両方ピンされる。
/// - `focus = exp` のとき、`auto_levels`（port 1）は `exp` の子孫（`affected`）なのでピンされず、
///   不変側の `mask`（port 2）だけが追加ピンされる。
#[test]
fn e66_diamond_focus_pins_only_invariant_side_inputs() {
    let engine = engine();
    let bg = make_image(256, 256, PixelFormat::Rgb8, 41);
    let shapes = BTreeMap::from([(InputId(0), bg.shape())]);
    let inputs = fin_one(&bg);

    let mut g = Graph::new_single();
    let exp = push_node(
        &mut g,
        "adjust.exposure",
        1,
        json!({"ev": 0.3}),
        vec![PortRef::Input { id: InputId(0) }],
        1,
    );
    let auto = push_node(
        &mut g,
        "adjust.auto_levels",
        1,
        json!({"clip": 1.0, "perChannel": false}),
        vec![PortRef::Node { id: exp }],
        2,
    );
    let mask_blank = push_node(
        &mut g,
        "image.blank",
        1,
        json!({"width": 256, "height": 256, "format": "gray8", "color": [180, 180, 180, 255]}),
        vec![],
        3,
    );
    let mask = push_node(
        &mut g,
        "adjust.exposure",
        1,
        json!({"ev": 0.1}),
        vec![PortRef::Node { id: mask_blank }],
        4,
    );
    let blend = push_node(
        &mut g,
        "layer.blend",
        1,
        json!({"mode": "normal", "opacity": 0.7, "offset": {"x": 0, "y": 0}}),
        vec![
            PortRef::Node { id: exp },
            PortRef::Node { id: auto },
            PortRef::Node { id: mask },
        ],
        5,
    );
    g.outputs[0].from = PortRef::Node { id: blend };

    let plan = engine.compile(&g, &shapes).unwrap();
    let fps = engine.fingerprints(&plan, &inputs).unwrap();

    // Case A: focus = auto → exp (port 0) と mask (port 2) は不変側として両方ピンされる
    let mut cache_a = NodeCache::new(64 * MIB);
    engine
        .render_cached(
            &plan,
            &inputs,
            &mut cache_a,
            &RenderOptions {
                focus: Some(auto),
                ..Default::default()
            },
            &NoMonitor,
        )
        .unwrap();
    assert!(
        cache_a.pins().contains(&fps.nodes[&exp]),
        "focus=auto: 不変側 exp がピンされる"
    );
    assert!(
        cache_a.pins().contains(&fps.nodes[&mask]),
        "focus=auto: 不変側 mask がピンされる"
    );

    // Case B: focus = exp → auto は exp の子孫（dirty）なのでピンされず、不変側 mask だけ追加ピンされる
    let mut cache_b = NodeCache::new(64 * MIB);
    engine
        .render_cached(
            &plan,
            &inputs,
            &mut cache_b,
            &RenderOptions {
                focus: Some(exp),
                ..Default::default()
            },
            &NoMonitor,
        )
        .unwrap();
    assert!(
        !cache_b.pins().contains(&fps.nodes[&auto]),
        "focus=exp: 子孫の auto は dirty 側なので誤ピンしない"
    );
    assert!(
        cache_b.pins().contains(&fps.nodes[&mask]),
        "focus=exp: 不変側 mask はピンされる"
    );
}

/// E66-4：幅優先順に並んだ 24MP 10 レイヤー・20 レイヤー `Graph` でも、`compile`・`compile_snapshot` が
/// 決定的 DFS トポロジ順へ正規化し、`estimate.peak` が深さ優先順と完全一致かつ $O(1)$（レイヤー数で増えない）
/// に抑えられること。また線形チェーンの順序不変と 5,000 ノードの非再帰安全性を確認する。
#[test]
fn e66_bfs_graph_normalized_to_dfs_keeps_estimate_peak_o1() {
    let engine = engine();
    let photo_24mp = Shape::Image {
        w: Dim::Exact(6000),
        h: Dim::Exact(4000),
        fmt: PixelFormat::Rgb8,
    };
    let shapes = BTreeMap::from([(InputId(0), photo_24mp)]);

    let mut peaks = Vec::new();
    for layers in [10usize, 20usize] {
        let (g_dfs, _, _) = build_layered_dag(6000, 4000, layers, 0.2, false);
        let (g_bfs, _, _) = build_layered_dag(6000, 4000, layers, 0.2, true);

        let p_dfs = engine.compile(&g_dfs, &shapes).unwrap();
        let p_bfs = engine.compile(&g_bfs, &shapes).unwrap();

        let sess = EditSession::open(&engine, &g_bfs, Digest::default(), HistoryLimits::default())
            .unwrap();
        let p_snap = engine
            .compile_snapshot(sess.current(), &shapes, None)
            .unwrap();
        assert_eq!(
            p_snap.node_ids(),
            p_bfs.node_ids(),
            "layers={layers}: compile_snapshot と compile の DFS 順が完全一致"
        );
        for i in 0..p_bfs.node_ids().len() {
            assert_eq!(
                p_snap.released_after(i),
                p_bfs.released_after(i),
                "layers={layers}: release_schedule も完全一致"
            );
        }

        let spec_dfs = EstimateSpec::new(3).all_inputs(&p_dfs, Source::Held);
        let spec_bfs = EstimateSpec::new(3).all_inputs(&p_bfs, Source::Held);
        let est_dfs = engine.estimate(&p_dfs, &spec_dfs, None).unwrap();
        let est_bfs = engine.estimate(&p_bfs, &spec_bfs, None).unwrap();
        assert_eq!(
            est_bfs.peak, est_dfs.peak,
            "layers={layers}: 幅優先入力の estimate.peak ({}) が DFS 順 ({}) と完全一致すること",
            est_bfs.peak, est_dfs.peak
        );
        assert!(
            est_bfs.peak < 512 * MIB,
            "layers={layers}: 24MP 多レイヤーの estimate.peak ({} MiB) が 512 MiB 未満に収まること",
            est_bfs.peak / MIB
        );
        peaks.push(est_bfs.peak);
    }
    assert_eq!(
        peaks[0], peaks[1],
        "10 レイヤーと 20 レイヤーで estimate.peak が O(1) 不変（{} vs {}）",
        peaks[0], peaks[1]
    );

    // 線形チェーンは従来の順序を 100% 維持し、5,000 ノードでもスタックあふれしない
    let mut deep = Graph::new_single();
    let mut expected_ids = Vec::with_capacity(5_000);
    for i in 0..5_000u64 {
        let id = deep
            .push_linear("image.flip", 1, json!({"axis": "horizontal"}), i)
            .unwrap();
        expected_ids.push(id);
    }
    let small = BTreeMap::from([(
        InputId(0),
        Shape::Image {
            w: Dim::Exact(16),
            h: Dim::Exact(16),
            fmt: PixelFormat::Rgb8,
        },
    )]);
    let p_deep = engine.compile(&deep, &small).unwrap();
    assert_eq!(p_deep.node_ids(), expected_ids);
}

/// E66-5：疎な全ゼロ `image.blank` の見積もりが 0 B であること（非ゼロ塗りは通常の 96 MiB）、
/// および 24MP 10 レイヤー基準構成（背景 1＋疎レイヤー 5＋調整 4）が 8 GB Mac 予算（2 GiB・予約枠 1 GiB）の
/// `CacheLease` でレベル 2 プレビュー・レベル 0 見積もりともに余裕をもって通ること。
#[test]
fn e66_sparse_blank_estimate_zero_bytes_and_24mp_10layer_fits_default_reserved() {
    let engine = engine();
    let photo_24mp = Shape::Image {
        w: Dim::Exact(6000),
        h: Dim::Exact(4000),
        fmt: PixelFormat::Rgb8,
    };
    let shapes = BTreeMap::from([(InputId(0), photo_24mp)]);

    // 1. 全ゼロ image.blank は見積もり 0 B、非ゼロ image.blank は 96 MiB
    let mut g_zero = Graph::new_single();
    let z = push_node(
        &mut g_zero,
        "image.blank",
        1,
        json!({"width": 6000, "height": 4000, "format": "rgba8", "color": [0, 0, 0, 0]}),
        vec![],
        1,
    );
    g_zero.outputs[0].from = PortRef::Node { id: z };
    let p_zero = engine.compile(&g_zero, &shapes).unwrap();
    let est_zero = engine
        .estimate(
            &p_zero,
            &EstimateSpec::new(3).all_inputs(&p_zero, Source::Held),
            None,
        )
        .unwrap();
    assert_eq!(est_zero.nodes[0].value, 0, "全ゼロ image.blank は 0 B");
    assert_eq!(est_zero.peak, 0);

    let mut g_solid = Graph::new_single();
    let s = push_node(
        &mut g_solid,
        "image.blank",
        1,
        json!({"width": 6000, "height": 4000, "format": "rgba8", "color": [10, 20, 30, 255]}),
        vec![],
        1,
    );
    g_solid.outputs[0].from = PortRef::Node { id: s };
    let p_solid = engine.compile(&g_solid, &shapes).unwrap();
    let est_solid = engine
        .estimate(
            &p_solid,
            &EstimateSpec::new(3).all_inputs(&p_solid, Source::Held),
            None,
        )
        .unwrap();
    assert_eq!(est_solid.nodes[0].value, 6000 * 4000 * 4);
    assert_eq!(est_solid.peak, 6000 * 4000 * 4);

    // 2. 24MP 10 レイヤー基準構成（背景 1＋疎レイヤー 5＋調整 4）が DFS 正規化＋疎見積もりで収まる（幅優先との一致は E66-4 で検証済み）
    let mut g10 = Graph::new_single();
    let mut spine = PortRef::Input { id: InputId(0) };
    for i in 0..5usize {
        let blank = push_node(
            &mut g10,
            "image.blank",
            1,
            json!({"width": 6000, "height": 4000, "format": "rgba8", "color": [0, 0, 0, 0]}),
            vec![],
            (i as u64) * 10 + 1,
        );
        let y0 = 200 + (i as i64) * 700;
        let paint = push_node(
            &mut g10,
            "paint.actions",
            1,
            json!({"actions": [stroke(&[(300, y0), (1200, y0 + 200)], 24, [240, 80, 40, 255])]}),
            vec![PortRef::Node { id: blank }],
            (i as u64) * 10 + 2,
        );
        let blend = push_node(
            &mut g10,
            "layer.blend",
            1,
            json!({"mode": "normal", "opacity": 0.85, "offset": {"x": 0, "y": 0}}),
            vec![spine, PortRef::Node { id: paint }],
            (i as u64) * 10 + 3,
        );
        spine = PortRef::Node { id: blend };
        if i < 4 {
            let adj = match i {
                0 => push_node(
                    &mut g10,
                    "adjust.exposure",
                    1,
                    json!({"ev": 0.25}),
                    vec![spine],
                    (i as u64) * 10 + 4,
                ),
                1 => push_node(
                    &mut g10,
                    "adjust.tone",
                    1,
                    json!({"contrast": 12.0, "highlights": -10.0, "shadows": 15.0}),
                    vec![spine],
                    (i as u64) * 10 + 4,
                ),
                2 => push_node(
                    &mut g10,
                    "adjust.hsl",
                    1,
                    json!({"mode": "adjust", "saturation": 10.0}),
                    vec![spine],
                    (i as u64) * 10 + 4,
                ),
                _ => push_node(
                    &mut g10,
                    "adjust.vibrance",
                    1,
                    json!({"vibrance": 15.0}),
                    vec![spine],
                    (i as u64) * 10 + 4,
                ),
            };
            spine = PortRef::Node { id: adj };
        }
    }
    g10.outputs[0].from = spine;

    let plan10 = engine.compile(&g10, &shapes).unwrap();
    let est10 = engine
        .estimate(
            &plan10,
            &EstimateSpec::new(3).all_inputs(&plan10, Source::Held),
            None,
        )
        .unwrap();
    // 8 GB Mac 予算（2 GiB）の default_reserved = 1 GiB の半分未満に収まる
    let budget_8gb = MemoryBudget::new(2 * GIB);
    let reserved = default_reserved(budget_8gb.total());
    assert_eq!(reserved, GIB);
    assert!(
        est10.peak < 350 * MIB,
        "24MP 10 レイヤー等倍見積もり {} MiB が 350 MiB 未満に収まること",
        est10.peak / MIB
    );
    let lp10 = engine.plan_level(&plan10, 2).unwrap();
    assert_eq!(lp10.fallback, None);
    let est10_lv2 = engine
        .estimate(
            &lp10.plan,
            &EstimateSpec::new(3).all_inputs(&lp10.plan, Source::Held),
            None,
        )
        .unwrap();
    assert!(
        est10_lv2.peak < 350 * MIB,
        "24MP 10 レイヤー・レベル 2 の見積もり {} MiB が 350 MiB 未満に収まること",
        est10_lv2.peak / MIB
    );

    // CacheLease 確保も default_reserved (1 GiB) 内で余裕で通る（入力 72 MiB 込み）
    let mut cache = NodeCache::new(reserved / 2);
    let lease = CacheLease::open(&budget_8gb, &mut cache, 0).unwrap();
    assert!(
        est10.peak + 72 * MIB < reserved,
        "等倍ピーク + 入力 72 MiB ({} MiB) が 1 GiB 予約枠内に収まる",
        (est10.peak + 72 * MIB) / MIB
    );
    drop(lease);
}

/// E66-6（回帰）：
/// 1. レベル 0 部分ビューポート（`render_view` で小矩形、`focus` ブランチが `Origin::Partial` で未キャッシュ）＋
///    タイトなキャッシュ容量（`2.5 * frame_bytes`、レベル 0 安全弁 `1.25 * frame_bytes`）でも、
///    `unpin_after` が未キャッシュ `focus` に架空バイト数を加算しないため、キャッシュ済みの下層メインチェーンが
///    ピンから外れず、別項目の圧力による追い出しを耐えて次のドラッグでキャッシュヒットすること。
/// 2. `pin_before` でも未登録の全ゼロ `image.blank` が `Op::output_bytes == 0 B` で見積もられ、
///    描画途中の追い出しで合流先のメインチェーンが誤って追い出されないこと。
#[test]
fn e66_level0_partial_view_unpin_after_keeps_cached_spine_pinned() {
    let engine = engine();
    let bg = make_image(512, 512, PixelFormat::Rgba8, 73); // 1 枚 = 1 MiB
    let shapes = BTreeMap::from([(InputId(0), bg.shape())]);
    let inputs = fin_one(&bg);
    let frame_bytes = bg.shape().value_bytes();
    assert_eq!(frame_bytes, MIB);

    // 1. レベル 0 部分表示（unpin_after のファントム計上回帰）
    let build_doc = |ev: f64| {
        let mut g = Graph::new_single();
        let spine_base = push_node(
            &mut g,
            "adjust.exposure",
            1,
            json!({"ev": 0.15}),
            vec![PortRef::Input { id: InputId(0) }],
            1,
        );
        let spine = push_node(
            &mut g,
            "adjust.exposure",
            1,
            json!({"ev": 0.25}),
            vec![PortRef::Node { id: spine_base }],
            2,
        );
        let top_blank = push_node(
            &mut g,
            "image.blank",
            1,
            json!({"width": 512, "height": 512, "format": "rgba8", "color": [90, 120, 150, 220]}),
            vec![],
            3,
        );
        let focus_op = push_node(
            &mut g,
            "adjust.exposure",
            1,
            json!({"ev": ev}),
            vec![PortRef::Node { id: top_blank }],
            4,
        );
        let mask_blank = push_node(
            &mut g,
            "image.blank",
            1,
            json!({"width": 512, "height": 512, "format": "gray8", "color": [180, 180, 180, 255]}),
            vec![],
            5,
        );
        let blend = push_node(
            &mut g,
            "layer.blend",
            1,
            json!({"mode": "normal", "opacity": 0.65, "offset": {"x": 0, "y": 0}}),
            vec![
                PortRef::Node { id: spine },
                PortRef::Node { id: focus_op },
                PortRef::Node { id: mask_blank },
            ],
            6,
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        (g, spine, focus_op, top_blank, mask_blank)
    };

    // 上限 2.5 MiB（レベル 0 の安全弁 50% = 1.25 MiB）
    let mut cache = NodeCache::new(frame_bytes * 5 / 2);

    // まず下層メインチェーン（spine = 1 MiB）と無関係な 1 MiB エントリをキャッシュへ載せる
    let mut g_spine = Graph::new_single();
    let s0 = push_node(
        &mut g_spine,
        "adjust.exposure",
        1,
        json!({"ev": 0.15}),
        vec![PortRef::Input { id: InputId(0) }],
        1,
    );
    let s1 = push_node(
        &mut g_spine,
        "adjust.exposure",
        1,
        json!({"ev": 0.25}),
        vec![PortRef::Node { id: s0 }],
        2,
    );
    g_spine.outputs[0].from = PortRef::Node { id: s1 };
    let p_spine = engine.compile(&g_spine, &shapes).unwrap();
    engine
        .render_cached(
            &p_spine,
            &inputs,
            &mut cache,
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap();

    let (g1, spine_id, focus_id, top_blank_id, mask_blank_id) = build_doc(0.3);
    let p1 = engine.compile(&g1, &shapes).unwrap();
    let fps1 = engine.fingerprints(&p1, &inputs).unwrap();
    let spine_fp = fps1.nodes[&spine_id];
    let other_fp = fps1.nodes[&s0]; // 同じ 1 MiB・ピン外になるメインチェーン上流
    assert!(cache.contains(&spine_fp));
    assert!(cache.contains(&other_fp));
    assert!(!cache.contains(&fps1.nodes[&focus_id]));
    assert!(!cache.contains(&fps1.nodes[&top_blank_id]));
    assert!(!cache.contains(&fps1.nodes[&mask_blank_id]));

    // レベル 0 部分ビューポート（128×128 の 1 タイルのみ）を描画：
    // focus_op / top_blank / mask_blank は Origin::Partial で cache.entries に載らない
    let partial_req = ViewRequest {
        output: OutputId(0),
        area: Area::rect(0, IRect::new(0, 0, 128, 128)),
        focus: Some(focus_id),
    };
    let v1 = engine
        .render_view(&p1, &inputs, &mut cache, &partial_req, None, &NoMonitor)
        .unwrap();
    assert!(
        !cache.contains(&fps1.nodes[&focus_id]),
        "レベル 0 部分表示では focus_op は未キャッシュのまま"
    );
    assert!(
        cache.contains(&spine_fp),
        "キャッシュ済みの下層メインチェーンがそのまま残っていること"
    );
    assert!(
        cache.pins().contains(&spine_fp),
        "unpin_after が未キャッシュ focus に架空計上せず、実在する下層メインチェーンをピン維持すること"
    );
    assert!(
        !cache.pins().contains(&fps1.nodes[&mask_blank_id]),
        "unpin_after では未キャッシュの合流候補（mask_blank）を pins に追加しないこと"
    );

    // 別の 1 MiB 外部登録でキャッシュ容量（2.5 MiB）を溢れさせ追い出しを走らせる：
    // ピン外の other_fp は追い出され、ピン済みの spine_fp は生き残ること
    let pressure = make_image(512, 512, PixelFormat::Rgba8, 99);
    let _ = cache.register_external(&pressure);
    assert!(
        !cache.contains(&other_fp),
        "ピン外エントリが追い出し対象になること"
    );
    assert!(
        cache.contains(&spine_fp),
        "ピン維持された下層メインチェーンは追い出しを耐えて残ること"
    );
    cache.unregister_external(&pressure);

    // 次のドラッグ（focus_op の ev を変更）をレベル 0 部分表示で描く：下層メインチェーンがキャッシュヒットし、
    // s0（未キャッシュ）を含め下層を 1 回も再計算しないこと
    let (g2, _, _, _, _) = build_doc(0.6);
    let p2 = engine.compile(&g2, &shapes).unwrap();
    let v2 = engine
        .render_view(
            &p2,
            &inputs,
            &mut cache,
            &partial_req,
            Some(&v1.view),
            &NoMonitor,
        )
        .unwrap();
    assert!(
        v2.stats.hits >= 1,
        "次の部分ビューポートドラッグで下層メインチェーンがキャッシュヒットすること（hits={}）",
        v2.stats.hits
    );
    assert!(
        !cache.contains(&other_fp),
        "下層上流 s0 は再計算されていないこと"
    );
    assert!(
        cache.pins().contains(&spine_fp),
        "2 回目のドラッグ後も下層メインチェーンがピン維持されること"
    );

    // 2. pin_before で未登録の全ゼロ image.blank が 0 B 見積もりされ、描画中の追い出しからメインチェーンを守ること
    let mut g_zero = Graph::new_single();
    let z_spine = push_node(
        &mut g_zero,
        "adjust.exposure",
        1,
        json!({"ev": 0.2}),
        vec![PortRef::Input { id: InputId(0) }],
        10,
    );
    let z_blank = push_node(
        &mut g_zero,
        "image.blank",
        1,
        json!({"width": 512, "height": 512, "format": "rgba8", "color": [0, 0, 0, 0]}),
        vec![],
        11,
    );
    // z_focus は全ゼロ blank を全面塗りつぶし（1 MiB 実体）→ 後段 3 ノードで途中追い出しを発生させる
    let z_focus = push_node(
        &mut g_zero,
        "paint.actions",
        1,
        json!({"actions": [PaintAction::Fill {
            color: PaintColor::Rgba([200, 100, 50, 255]),
            tolerance: 0,
            connectivity: Connectivity::Four,
            contiguous: false,
            frame: 0,
            at: IPoint { x: 0, y: 0 },
        }]}),
        vec![PortRef::Node { id: z_blank }],
        12,
    );
    let z_post1 = push_node(
        &mut g_zero,
        "adjust.exposure",
        1,
        json!({"ev": 0.1}),
        vec![PortRef::Node { id: z_focus }],
        13,
    );
    let z_post2 = push_node(
        &mut g_zero,
        "adjust.exposure",
        1,
        json!({"ev": 0.1}),
        vec![PortRef::Node { id: z_post1 }],
        14,
    );
    let z_post3 = push_node(
        &mut g_zero,
        "adjust.exposure",
        1,
        json!({"ev": 0.1}),
        vec![PortRef::Node { id: z_post2 }],
        15,
    );
    let z_blend = push_node(
        &mut g_zero,
        "layer.blend",
        1,
        json!({"mode": "normal", "opacity": 0.5, "offset": {"x": 0, "y": 0}}),
        vec![PortRef::Node { id: z_spine }, PortRef::Node { id: z_post3 }],
        16,
    );
    g_zero.outputs[0].from = PortRef::Node { id: z_blend };
    let p_zero = engine.compile(&g_zero, &shapes).unwrap();
    let fps_zero = engine.fingerprints(&p_zero, &inputs).unwrap();

    // 上限 4.5 MiB（レベル 0 安全弁 2.25 MiB）：
    // z_blank (0 B) + z_focus (1 MiB) + z_spine (1 MiB) = 2.0 MiB <= 2.25 MiB なので
    // pin_before で z_spine がピンされ、z_post3 / z_blend 挿入時の途中追い出しを生き残る
    let mut cache_zero = NodeCache::new(frame_bytes * 9 / 2);
    engine
        .render_cached(
            &p_zero,
            &inputs,
            &mut cache_zero,
            &RenderOptions {
                focus: Some(z_focus),
                ..Default::default()
            },
            &NoMonitor,
        )
        .unwrap();
    assert!(
        cache_zero.contains(&fps_zero.nodes[&z_spine]),
        "pin_before が全ゼロ image.blank を 0 B 扱いすることで z_spine が途中追い出しされず残ること"
    );
    assert!(
        cache_zero.pins().contains(&fps_zero.nodes[&z_spine]),
        "描画後も z_spine がピン維持されること"
    );
}
