//! M21 段 1 受け入れテスト（E69。docs/editing.md §21.1・§21.2・§21.7）：
//!
//! 1. `Reach::Empty` 最適化：
//!    - `Fingerprint::of_shape` による `Dim::Exact` 確定形ポートの指紋分離（上流調整変更でマスク・整えキャッシュ 100% ヒット、
//!      寸法変化で再計算、無効ノードは従来どおり入力 0 の画素指紋パススルー、`verify_hits: true` 完全一致）。
//!    - `plan_level` パス 1 の `full_set` 閉包除外とパス 2 `SeamBuilder` 0 入力 `image.blank` ダミーキャリア合成
//!      （新規筆マスク `mask.shape(empty) → mask.paint` でもメインチェーンがレベル 2 のまま高速評価され、等倍とレベル 2 でキャッシュ共有）。
//!    - `image.trim_alpha`（`Dim::AtMost`）下流では `mask.shape` が `Reach::Global` を返し実寸変化に安全追従する。
//! 2. `mask.shape` v1（`empty`/`rect`/`ellipse`/`path`・`1/256 px` 固定小数点・`1/512 px` 256 ビット整数楕円・
//!    `i128` `div_round_half_even` パス交点・非 AA 画素中心点包含・`Gray8`/`Gray16`・素朴参照一致・範囲描画・プレビューレベル）。
//! 3. `mask.paint` v1（`Gray8`/`Gray16` 専用・`add`/`subtract`・減算ゼロ復帰 `Tile::Zero`・`AppendItems` E21 全切れ目一致・
//!    `MAX_PAINT_WORK`・`work_bytes`・`Preview::FullOnly`）。
//! 4. `mask.combine` v1（`add`/`subtract`/`intersect`・`Gray8`+`Gray16` 昇格・異サイズ・`Tile::Zero` / `shares_tile` O(1) 短絡）。
//! 5. `mask.refine` v1（`morph → feather → invert` 凍結順・正 8 角形 4 パス単一窓クランプ VHGW［全半径 `r=1..=100`・穴なし・
//!    素朴参照一致・タイル角一致］・`feather` `BlurSpace::Encoded` とゼロタイル短絡・併用時 `apply_region` `fallbacks == 0`）。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;

use kura_engine::doc::{Graph, InputId, Node, NodeId, OutputId, PortRef};
use kura_engine::geom::{FIXED_COORD_LIMIT, FixedRect, IPoint, IRect, div_round_half_even};
use kura_engine::monitor::NoMonitor;
use kura_engine::ops::mask::paint::{MaskActionList, MaskPaintAction, MaskPaintMode};
use kura_engine::ops::mask::refine::morph_steps;
use kura_engine::paint::{Brush, BrushShape, FixedPointList, PointList};
use kura_engine::render::area::AreaRequest;
use kura_engine::render::cache::{FingerprintedInput, NodeCache, RenderOptions};
use kura_engine::render::region::{Area, Reach};
use kura_engine::render::{Engine, InputValue};
use kura_engine::session::{CommitMode, Edit, EditSession, HistoryLimits};
use kura_engine::shape::Shape;
use kura_engine::testgen::InputGen;
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster, TILE, Value};
use kura_engine::{Digest, IssueCode};
use kura_test_support::testing::region::check_region;
use kura_test_support::testing::{multi_node_graph, render_multi_with};
use serde_json::json;

fn engine() -> Engine {
    Engine::new().unwrap()
}

fn plain(v: Value) -> BTreeMap<InputId, InputValue> {
    BTreeMap::from([(
        InputId(0),
        InputValue {
            value: v,
            source: Digest::default(),
        },
    )])
}

fn fin(v: Value) -> BTreeMap<InputId, FingerprintedInput> {
    BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(v, Digest::default()).unwrap(),
    )])
}

fn shapes(v: &Value) -> BTreeMap<InputId, Shape> {
    BTreeMap::from([(InputId(0), v.shape())])
}

fn image_of(v: &Value) -> &Image {
    match v {
        Value::Image(img) => img,
        _ => panic!("expected image"),
    }
}

fn read_gray(r: &Raster, x: u32, y: u32) -> u16 {
    let tx = x / TILE;
    let ty = y / TILE;
    let tr = r.tile_rect(tx, ty);
    let lx = (x - tr.x as u32) as usize;
    let ly = (y - tr.y as u32) as usize;
    let tile = r.tile(tx, ty);
    let idx = ly * tr.w as usize + lx;
    match r.format() {
        PixelFormat::Gray8 => u16::from(tile[idx]),
        PixelFormat::Gray16 => u16::from_le_bytes([tile[idx * 2], tile[idx * 2 + 1]]),
        other => panic!("expected gray format, got {other:?}"),
    }
}

fn round_div_u64(n: u64, d: u64) -> u64 {
    (2 * n + d) / (2 * d)
}

fn render_one(engine: &Engine, op: &str, params: serde_json::Value, inputs: &[Value]) -> Value {
    let g = multi_node_graph(op, 1, params, inputs.len()).unwrap();
    render_multi_with(engine, &g, inputs, Digest::default(), &NoMonitor).unwrap()
}

fn gray_image(w: u32, h: u32, fmt: PixelFormat, fill: u16) -> Value {
    let bytes = match fmt {
        PixelFormat::Gray8 => vec![fill as u8],
        PixelFormat::Gray16 => fill.to_le_bytes().to_vec(),
        _ => panic!("gray format only"),
    };
    Value::Image(Arc::new(Image {
        px: Raster::filled(w, h, fmt, None, &bytes).unwrap(),
        meta: ImageMeta::default(),
    }))
}

fn push_node(g: &mut Graph, op: &str, params: serde_json::Value, inputs: Vec<PortRef>) -> NodeId {
    let id = NodeId(g.next_id);
    g.next_id += 1;
    g.nodes.push(Node {
        id,
        op: op.into(),
        v: 1,
        params,
        inputs,
        seed: 0,
        enabled: true,
        meta: None,
    });
    id
}

// =========================================================================
// 1. Reach::Empty 指紋分離・plan_level パス 2 ダミーキャリア・Dim::AtMost 健全性
// =========================================================================

#[test]
fn e69_reach_empty_fingerprint_hits_cache_when_upstream_pixels_change() {
    let eng = engine();
    let img = InputGen::Noise {
        w: 320,
        h: 260,
        fmt: PixelFormat::Rgb8,
        seed: 1,
    }
    .generate()
    .unwrap();

    let build = |ev: f64| {
        let mut g = Graph::new_single();
        let exp = push_node(
            &mut g,
            "adjust.exposure",
            json!({ "ev": ev }),
            vec![PortRef::Input { id: InputId(0) }],
        );
        let top = push_node(
            &mut g,
            "adjust.exposure",
            json!({ "ev": 1.0 }),
            vec![PortRef::Node { id: exp }],
        );
        let shp = push_node(
            &mut g,
            "mask.shape",
            json!({
                "kind": "ellipse",
                "rect": { "x": 10 * 256, "y": 12 * 256, "w": 180 * 256, "h": 140 * 256 },
                "antialias": true
            }),
            vec![PortRef::Node { id: exp }],
        );
        let refn = push_node(
            &mut g,
            "mask.refine",
            json!({ "morph": 4, "feather": 3.0, "invert": false }),
            vec![PortRef::Node { id: shp }],
        );
        let blend = push_node(
            &mut g,
            "layer.blend",
            json!({ "mode": "normal", "opacity": 1.0, "offset": { "x": 0, "y": 0 } }),
            vec![
                PortRef::Node { id: exp },
                PortRef::Node { id: top },
                PortRef::Node { id: refn },
            ],
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        (g, shp, refn)
    };

    let (g1, shp_id, refn_id) = build(0.2);
    let (g2, _, _) = build(0.8);
    let p1 = eng.compile(&g1, &shapes(&img)).unwrap();
    let p2 = eng.compile(&g2, &shapes(&img)).unwrap();
    let fi = fin(img.clone());

    let fp1 = eng.fingerprints(&p1, &fi).unwrap();
    let fp2 = eng.fingerprints(&p2, &fi).unwrap();
    assert_eq!(fp1.nodes[&shp_id], fp2.nodes[&shp_id]);
    assert_eq!(fp1.nodes[&refn_id], fp2.nodes[&refn_id]);
    // 同じ形の別画像でも同じ Shape 指紋になること
    let other_same_shape = InputGen::Noise {
        w: 320,
        h: 260,
        fmt: PixelFormat::Rgb8,
        seed: 99,
    }
    .generate()
    .unwrap();
    let fp_other = eng.fingerprints(&p1, &fin(other_same_shape)).unwrap();
    assert_eq!(fp1.nodes[&shp_id], fp_other.nodes[&shp_id]);
    // 寸法が変われば指紋も変わること
    let resized = InputGen::Noise {
        w: 321,
        h: 260,
        fmt: PixelFormat::Rgb8,
        seed: 1,
    }
    .generate()
    .unwrap();
    let p_res = eng.compile(&g1, &shapes(&resized)).unwrap();
    let fp_res = eng.fingerprints(&p_res, &fin(resized)).unwrap();
    assert_ne!(fp1.nodes[&shp_id], fp_res.nodes[&shp_id]);

    let mut cache = NodeCache::new(64 << 20);
    let opts = RenderOptions {
        digests: true,
        focus: None,
        verify_hits: true,
    };
    let r1 = eng
        .render_cached(&p1, &fi, &mut cache, &opts, &NoMonitor)
        .unwrap();
    assert_eq!(r1.stats.misses, 5);

    // 上流 exposure のみ変更：mask.shape と mask.refine が 2 件ともキャッシュヒット（再計算 0）
    let r2 = eng
        .render_cached(&p2, &fi, &mut cache, &opts, &NoMonitor)
        .unwrap();
    assert_eq!(r2.stats.hits, 2);
    assert_eq!(r2.stats.misses, 3);
    assert_eq!(r2.stats.verified, 2);
    let ref_full = eng.render(&p2, &plain(img), &NoMonitor).unwrap();
    assert_eq!(r2.outputs[0].digest, Some(ref_full.outputs[0].digest));
}

#[test]
fn e69_disabled_mask_shape_passes_through_pixel_fingerprint() {
    let eng = engine();
    let img_a = InputGen::Noise {
        w: 40,
        h: 30,
        fmt: PixelFormat::Rgb8,
        seed: 10,
    }
    .generate()
    .unwrap();
    let img_b = InputGen::Noise {
        w: 40,
        h: 30,
        fmt: PixelFormat::Rgb8,
        seed: 20,
    }
    .generate()
    .unwrap();

    let mut g = multi_node_graph("mask.shape", 1, json!({ "kind": "empty" }), 1).unwrap();
    g.nodes[0].enabled = false;
    let plan = eng.compile(&g, &shapes(&img_a)).unwrap();
    let fa = fin(img_a.clone());
    let fb = fin(img_b.clone());
    let fpa = eng.fingerprints(&plan, &fa).unwrap();
    let fpb = eng.fingerprints(&plan, &fb).unwrap();
    assert_ne!(fpa.outputs[0].1, fpb.outputs[0].1);

    let mut cache = NodeCache::new(8 << 20);
    let opts = RenderOptions {
        digests: true,
        focus: None,
        verify_hits: true,
    };
    let ra = eng
        .render_cached(&plan, &fa, &mut cache, &opts, &NoMonitor)
        .unwrap();
    let rb = eng
        .render_cached(&plan, &fb, &mut cache, &opts, &NoMonitor)
        .unwrap();
    assert_eq!(ra.outputs[0].digest, Some(img_a.digest().unwrap()));
    assert_eq!(rb.outputs[0].digest, Some(img_b.digest().unwrap()));
    assert_ne!(ra.outputs[0].digest, rb.outputs[0].digest);
}

#[test]
fn e69_plan_level_empty_carrier_keeps_spine_scaled_for_mask_paint() {
    let eng = engine();
    let img = InputGen::Noise {
        w: 400,
        h: 320,
        fmt: PixelFormat::Rgb8,
        seed: 7,
    }
    .generate()
    .unwrap();

    let mut g = Graph::new_single();
    let exp = push_node(
        &mut g,
        "adjust.exposure",
        json!({ "ev": 0.5 }),
        vec![PortRef::Input { id: InputId(0) }],
    );
    let top = push_node(
        &mut g,
        "adjust.exposure",
        json!({ "ev": 1.2 }),
        vec![PortRef::Node { id: exp }],
    );
    let shp = push_node(
        &mut g,
        "mask.shape",
        json!({ "kind": "empty" }),
        vec![PortRef::Node { id: exp }],
    );
    let pts = PointList(vec![IPoint { x: 40, y: 40 }, IPoint { x: 200, y: 180 }]);
    let paint = push_node(
        &mut g,
        "mask.paint",
        json!({
            "actions": [{
                "mode": "add",
                "value": 255,
                "brush": { "shape": "circle", "size": 15 },
                "points": pts,
            }]
        }),
        vec![PortRef::Node { id: shp }],
    );
    let blend = push_node(
        &mut g,
        "layer.blend",
        json!({ "mode": "normal", "opacity": 1.0, "offset": { "x": 0, "y": 0 } }),
        vec![
            PortRef::Node { id: exp },
            PortRef::Node { id: top },
            PortRef::Node { id: paint },
        ],
    );
    g.outputs[0].from = PortRef::Node { id: blend };

    let p0 = eng.compile(&g, &shapes(&img)).unwrap();
    let lp = eng.plan_level(&p0, 2).unwrap();
    assert!(lp.fallback.is_none(), "fallback={:?}", lp.fallback);
    assert_eq!(lp.plan.level(), 2);

    // メインチェーン exp はレベル 2 のまま、mask.shape と mask.paint だけ等倍（レベル 0）
    assert_eq!(
        lp.plan.node_level(exp),
        Some(2),
        "メインチェーンが full_set に落ちてはいけない"
    );
    assert_eq!(lp.plan.node_level(top), Some(2));
    assert_eq!(lp.plan.node_level(blend), Some(2));
    assert_eq!(lp.plan.node_level(shp), Some(0));
    assert_eq!(lp.plan.node_level(paint), Some(0));
    // mask.shape の入力 0 は予約帯の 0 入力 image.blank ダミーキャリアへ差し替わっている
    let carrier_ref = lp.plan.node_inputs(shp).unwrap()[0];
    let PortRef::Node { id: carrier_id } = carrier_ref else {
        panic!("expected synthetic blank carrier node");
    };
    assert_eq!(lp.plan.node_op_id(carrier_id), Some("image.blank"));
    assert!(lp.plan.node_inputs(carrier_id).unwrap().is_empty());
    assert_eq!(lp.plan.node_level(carrier_id), Some(0));

    // 等倍でキャッシュに入れた mask.shape / mask.paint がレベル 2 でそのままヒットする（verify_hits 通過）
    let fi = fin(img);
    let mut cache = NodeCache::new(64 << 20);
    let opts0 = RenderOptions {
        digests: true,
        focus: None,
        verify_hits: true,
    };
    eng.render_cached(&p0, &fi, &mut cache, &opts0, &NoMonitor)
        .unwrap();

    let opts2 = RenderOptions {
        digests: false,
        focus: None,
        verify_hits: true,
    };
    let r2 = eng
        .render_cached(&lp.plan, &fi, &mut cache, &opts2, &NoMonitor)
        .unwrap();
    assert_eq!(image_of(&r2.outputs[0].value).px.width(), 100);
    assert_eq!(image_of(&r2.outputs[0].value).px.height(), 80);
    // mask.shape と mask.paint は等倍キャッシュと指紋一致してヒット（最低 1 件以上ヒット）
    let fp0 = eng.fingerprints(&p0, &fi).unwrap();
    let fp2 = eng.fingerprints(&lp.plan, &fi).unwrap();
    assert_eq!(fp0.nodes[&shp], fp2.nodes[&shp]);
    assert_eq!(fp0.nodes[&paint], fp2.nodes[&paint]);
    assert!(r2.stats.hits >= 1, "hits={}", r2.stats.hits);
}

#[test]
fn e69_trim_alpha_at_most_tracks_runtime_size_without_stale_cache() {
    let eng = engine();
    let sprite_a = InputGen::Sprite {
        w: 80,
        h: 60,
        rect: IRect::new(10, 10, 30, 20),
    }
    .generate()
    .unwrap();
    let sprite_b = InputGen::Sprite {
        w: 80,
        h: 60,
        rect: IRect::new(5, 5, 50, 40),
    }
    .generate()
    .unwrap();
    assert_eq!(sprite_a.shape(), sprite_b.shape());

    let mut g = Graph::new_single();
    let trim = push_node(
        &mut g,
        "image.trim_alpha",
        json!({ "threshold": 0, "mode": "union" }),
        vec![PortRef::Input { id: InputId(0) }],
    );
    let shp = push_node(
        &mut g,
        "mask.shape",
        json!({
            "kind": "rect",
            "rect": { "x": 0, "y": 0, "w": 100 * 256, "h": 100 * 256 },
            "antialias": true
        }),
        vec![PortRef::Node { id: trim }],
    );
    g.outputs[0].from = PortRef::Node { id: shp };

    let plan = eng.compile(&g, &shapes(&sprite_a)).unwrap();
    // Dim::AtMost 入力では mask.shape の reach_for(0) が Global であること
    let shape_op = eng
        .registry()
        .all()
        .into_iter()
        .find(|o| o.id() == "mask.shape" && o.version() == 1)
        .unwrap();
    let trim_shape = plan.node_shape(trim).unwrap();
    let shape_params = shape_op
        .parse(&json!({
            "kind": "rect",
            "rect": { "x": 0, "y": 0, "w": 100 * 256, "h": 100 * 256 },
            "antialias": true
        }))
        .unwrap();
    assert_eq!(
        shape_op
            .reach_for(shape_params.as_ref(), &[trim_shape], 0)
            .unwrap(),
        Reach::Global
    );

    let mut cache = NodeCache::new(16 << 20);
    let opts = RenderOptions {
        digests: true,
        focus: None,
        verify_hits: true,
    };
    let ra = eng
        .render_cached(&plan, &fin(sprite_a), &mut cache, &opts, &NoMonitor)
        .unwrap();
    let rb = eng
        .render_cached(&plan, &fin(sprite_b), &mut cache, &opts, &NoMonitor)
        .unwrap();
    assert_eq!(
        (
            image_of(&ra.outputs[0].value).px.width(),
            image_of(&ra.outputs[0].value).px.height()
        ),
        (30, 20)
    );
    assert_eq!(
        (
            image_of(&rb.outputs[0].value).px.width(),
            image_of(&rb.outputs[0].value).px.height()
        ),
        (50, 40)
    );
    // plan_level でも安全に通る
    let lp = eng.plan_level(&plan, 1).unwrap();
    assert!(lp.fallback.is_none());
}

// =========================================================================
// 2. mask.shape v1：整数凍結式・素朴参照一致・FixedPointList・疎ゼロタイル
// =========================================================================

fn naive_ellipse_pixel(r: FixedRect, x: u32, y: u32, aa: bool, max_val: u64) -> u16 {
    if r.w == 0 || r.h == 0 {
        return 0;
    }
    let rw = u128::from(r.w);
    let rh = u128::from(r.h);
    let rw2 = rw * rw;
    let rh2 = rh * rh;
    let cx2 = 2 * i128::from(r.x) + i128::from(r.w);
    let cy2 = 2 * i128::from(r.y) + i128::from(r.h);
    let span = |ys: i128| -> Option<(i128, i128)> {
        let dy = (2 * ys - cy2).unsigned_abs();
        if dy >= rh {
            return None;
        }
        let rem = rh2 - dy * dy;
        let q = (rw2 * rem) / rh2;
        let dx = q.isqrt() as i128;
        Some((cx2 - dx, cx2 + dx))
    };
    if !aa {
        let yc = 256 * i128::from(y) + 128;
        let xc2 = 512 * i128::from(x) + 256;
        return match span(yc) {
            Some((l, rr)) if l <= xc2 && xc2 <= rr => max_val as u16,
            _ => 0,
        };
    }
    let px0 = 512 * i128::from(x);
    let px1 = px0 + 512;
    let mut cov = 0u64;
    for s in 0..8i128 {
        let ys = 256 * i128::from(y) + 32 * s + 16;
        if let Some((l, rr)) = span(ys) {
            let ov = (rr.min(px1) - l.max(px0)).max(0);
            cov += ov as u64;
        }
    }
    round_div_u64(cov * max_val, 4096) as u16
}

fn naive_path_pixel(
    subpaths: &[Vec<IPoint>],
    even_odd: bool,
    x: u32,
    y: u32,
    aa: bool,
    max_val: u64,
) -> u16 {
    let mut edges: Vec<(i64, i64, i64, i64, i32)> = Vec::new();
    for sp in subpaths {
        if sp.len() < 3 {
            continue;
        }
        for i in 0..sp.len() {
            let a = sp[i];
            let b = sp[(i + 1) % sp.len()];
            if a.y == b.y {
                continue;
            }
            if a.y < b.y {
                edges.push((a.x, a.y, b.x, b.y, 1));
            } else {
                edges.push((b.x, b.y, a.x, a.y, -1));
            }
        }
    }
    let scan_spans = |ys: i64| -> Vec<(i128, i128)> {
        let mut xs: Vec<(i128, i32)> = Vec::new();
        for &(x0, y0, x1, y1, dir) in &edges {
            if y0 <= ys && ys < y1 {
                let num = (i128::from(x1) - i128::from(x0)) * (i128::from(ys) - i128::from(y0));
                let den = i128::from(y1) - i128::from(y0);
                let dx = div_round_half_even(num, den).unwrap();
                xs.push((i128::from(x0) + i128::from(dx), dir));
            }
        }
        xs.sort_by_key(|&(xv, _)| xv);
        let mut spans = Vec::new();
        let mut winding = 0i32;
        let mut parity = false;
        let mut start: Option<i128> = None;
        for (xv, dir) in xs {
            let was_in = if even_odd { parity } else { winding != 0 };
            if even_odd {
                parity = !parity;
            } else {
                winding += dir;
            }
            let now_in = if even_odd { parity } else { winding != 0 };
            match (was_in, now_in) {
                (false, true) => start = Some(xv),
                (true, false) => {
                    if let Some(s) = start.take()
                        && s < xv
                    {
                        spans.push((s, xv));
                    }
                }
                _ => {}
            }
        }
        spans
    };
    if !aa {
        let yc = 256 * i64::from(y) + 128;
        let xc = 256 * i128::from(x) + 128;
        let inside = scan_spans(yc).into_iter().any(|(l, r)| l <= xc && xc < r);
        return if inside { max_val as u16 } else { 0 };
    }
    let px0 = 256 * i128::from(x);
    let px1 = px0 + 256;
    let mut cov = 0u64;
    for s in 0..8i64 {
        let ys = 256 * i64::from(y) + 32 * s + 16;
        for (l, r) in scan_spans(ys) {
            cov += (r.min(px1) - l.max(px0)).max(0) as u64;
        }
    }
    round_div_u64(cov * max_val, 2048) as u16
}

#[test]
fn e69_mask_shape_matches_naive_reference_and_sparse_zero_tiles() {
    let eng = engine();
    let ref_img = InputGen::Noise {
        w: 64,
        h: 48,
        fmt: PixelFormat::Rgb8,
        seed: 1,
    }
    .generate()
    .unwrap();

    // 1. empty：全タイル Zero、キャッシュ占有 0 B
    let empty_g = multi_node_graph(
        "mask.shape",
        1,
        json!({ "kind": "empty", "format": "gray8" }),
        1,
    )
    .unwrap();
    let empty_p = eng.compile(&empty_g, &shapes(&ref_img)).unwrap();
    let mut zcache = NodeCache::new(8 << 20);
    let empty_r = eng
        .render_cached(
            &empty_p,
            &fin(ref_img.clone()),
            &mut zcache,
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap();
    let er = &image_of(&empty_r.outputs[0].value).px;
    assert_eq!(er.format(), PixelFormat::Gray8);
    assert!(er.is_zero_tile(0, 0));
    assert_eq!(zcache.bytes(), 0);

    // 2. 整数座標 rect は AA=true でも厳密 0 / M
    let int_rect_out = render_one(
        &eng,
        "mask.shape",
        json!({
            "kind": "rect",
            "rect": { "x": 5 * 256, "y": 4 * 256, "w": 12 * 256, "h": 9 * 256 },
            "antialias": true,
            "format": "gray16"
        }),
        std::slice::from_ref(&ref_img),
    );
    let rr = &image_of(&int_rect_out).px;
    for y in 0..48 {
        for x in 0..64 {
            let want = if (5..17).contains(&x) && (4..13).contains(&y) {
                65_535
            } else {
                0
            };
            assert_eq!(read_gray(rr, x, y), want, "({x},{y})");
        }
    }

    // 3. 楕円（奇数幅・小数座標・AA オン/オフ・Gray8/Gray16）：素朴参照と全画素一致
    for (rect, aa, fmt_str, max_v) in [
        (
            FixedRect {
                x: 7 * 256 + 13,
                y: 5 * 256 + 77,
                w: 31 * 256 + 111,
                h: 23 * 256 + 5,
            },
            true,
            "gray8",
            255u64,
        ),
        (
            FixedRect {
                x: -3 * 256 + 50,
                y: 2 * 256 + 1,
                w: 29 * 256 + 3,
                h: 35 * 256 + 127,
            },
            true,
            "gray16",
            65_535u64,
        ),
        (
            FixedRect {
                x: 10 * 256 + 33,
                y: 8 * 256 + 19,
                w: 25 * 256 + 7,
                h: 19 * 256 + 9,
            },
            false,
            "gray8",
            255u64,
        ),
    ] {
        let out = render_one(
            &eng,
            "mask.shape",
            json!({
                "kind": "ellipse",
                "rect": rect,
                "antialias": aa,
                "format": fmt_str
            }),
            std::slice::from_ref(&ref_img),
        );
        let r = &image_of(&out).px;
        for y in 0..48 {
            for x in 0..64 {
                assert_eq!(
                    read_gray(r, x, y),
                    naive_ellipse_pixel(rect, x, y, aa, max_v),
                    "ellipse aa={aa} fmt={fmt_str} ({x},{y})"
                );
            }
        }
    }

    // 4. パス（星型自己交差：nonzero vs evenodd、穴あき複数サブパス、2点以下無視、AA オン/オフ）
    let star = vec![
        IPoint {
            x: 32 * 256,
            y: 4 * 256 + 17,
        },
        IPoint {
            x: 40 * 256 + 90,
            y: 42 * 256 + 13,
        },
        IPoint {
            x: 8 * 256 + 120,
            y: 18 * 256 + 200,
        },
        IPoint {
            x: 56 * 256 + 40,
            y: 18 * 256 + 200,
        },
        IPoint {
            x: 24 * 256 + 11,
            y: 42 * 256 + 13,
        },
    ];
    let degenerate = vec![IPoint { x: 0, y: 0 }, IPoint { x: 1000, y: 1000 }];
    let subpaths = vec![star.clone(), degenerate.clone()];
    let packed: Vec<FixedPointList> = subpaths.iter().cloned().map(FixedPointList).collect();

    for (rule, even_odd) in [("nonzero", false), ("evenodd", true)] {
        for aa in [true, false] {
            let out = render_one(
                &eng,
                "mask.shape",
                json!({
                    "kind": "path",
                    "path": packed,
                    "fillRule": rule,
                    "antialias": aa,
                    "format": "gray8"
                }),
                std::slice::from_ref(&ref_img),
            );
            let r = &image_of(&out).px;
            for y in 0..48 {
                for x in 0..64 {
                    assert_eq!(
                        read_gray(r, x, y),
                        naive_path_pixel(&subpaths, even_odd, x, y, aa, 255),
                        "path rule={rule} aa={aa} ({x},{y})"
                    );
                }
            }
        }
    }

    // 5. 外接矩形外タイルは O(1) で Tile::Zero（2 タイル×2 タイル中、左上に小矩形 → 残り 3 タイル Zero）
    let big = InputGen::Noise {
        w: 520,
        h: 520,
        fmt: PixelFormat::Rgb8,
        seed: 2,
    }
    .generate()
    .unwrap();
    let sparse = render_one(
        &eng,
        "mask.shape",
        json!({
            "kind": "rect",
            "rect": { "x": 10 * 256, "y": 10 * 256, "w": 50 * 256, "h": 50 * 256 },
            "antialias": true
        }),
        &[big],
    );
    let sr = &image_of(&sparse).px;
    assert!(!sr.is_zero_tile(0, 0));
    assert!(sr.is_zero_tile(1, 0));
    assert!(sr.is_zero_tile(0, 1));
    assert!(sr.is_zero_tile(1, 1));

    // 6. 巨大座標（256 ビット楕円 mul/div 境界）でもオーバーフローや panic なし
    let huge_ok = render_one(
        &eng,
        "mask.shape",
        json!({
            "kind": "ellipse",
            "rect": {
                "x": -10_000_000i64 * 256,
                "y": -10_000_000i64 * 256,
                "w": 20_000_000u64 * 256,
                "h": 20_000_000u64 * 256,
            },
            "antialias": true
        }),
        &[ref_img],
    );
    assert_eq!(read_gray(&image_of(&huge_ok).px, 10, 10), 255);

    // 7. 範囲外 FixedRect・FixedPointList は拒否
    let bad_g = multi_node_graph(
        "mask.shape",
        1,
        json!({
            "kind": "rect",
            "rect": { "x": FIXED_COORD_LIMIT + 1, "y": 0, "w": 256, "h": 256 }
        }),
        1,
    )
    .unwrap();
    let errs = eng
        .compile(&bad_g, &shapes(&gray_image(8, 8, PixelFormat::Gray8, 0)))
        .err()
        .unwrap();
    assert_eq!(errs.0[0].code, IssueCode::OutOfRange);
}

// =========================================================================
// 3. mask.paint v1：Gray8/16 専用・ゼロ再圧縮・AppendItems E21・FullOnly
// =========================================================================

#[test]
fn e69_mask_paint_appended_matches_full_and_compacts_zero_tiles() {
    let eng = engine();
    let blank = gray_image(300, 300, PixelFormat::Gray8, 0);

    // 非グレー入力は推論で拒否
    let rgb = InputGen::Noise {
        w: 16,
        h: 16,
        fmt: PixelFormat::Rgb8,
        seed: 1,
    }
    .generate()
    .unwrap();
    let bad = multi_node_graph("mask.paint", 1, json!({ "actions": [] }), 1).unwrap();
    assert_eq!(
        eng.compile(&bad, &shapes(&rgb)).err().unwrap().0[0].code,
        IssueCode::BadInput
    );

    // セッション AppendItems で足す → 減算で完全に消す → Tile::Zero 復帰
    let a1 = MaskPaintAction {
        mode: MaskPaintMode::Add,
        value: 200,
        brush: Brush {
            shape: BrushShape::Circle,
            size: 9,
        },
        points: PointList(vec![IPoint { x: 20, y: 20 }, IPoint { x: 40, y: 40 }]),
    };
    let a2 = MaskPaintAction {
        mode: MaskPaintMode::Add,
        value: 100,
        brush: Brush {
            shape: BrushShape::Square,
            size: 5,
        },
        points: PointList(vec![IPoint { x: 20, y: 20 }, IPoint { x: 280, y: 280 }]),
    };
    let a3 = MaskPaintAction {
        mode: MaskPaintMode::Subtract,
        value: 255,
        brush: Brush {
            shape: BrushShape::Circle,
            size: 13,
        },
        points: PointList(vec![IPoint { x: 20, y: 20 }, IPoint { x: 40, y: 40 }]),
    };

    let init = multi_node_graph("mask.paint", 1, json!({ "actions": [a1.clone()] }), 1).unwrap();
    let mut sess =
        EditSession::open(&eng, &init, Digest::default(), HistoryLimits::default()).unwrap();
    let mut cache = NodeCache::new(32 << 20);
    let opts = RenderOptions {
        digests: true,
        focus: None,
        verify_hits: true,
    };
    let fi = fin(blank.clone());

    let p1 = eng
        .compile_snapshot(sess.current(), &shapes(&blank), None)
        .unwrap();
    let node_id = sess.current().nodes().next().unwrap().id;
    let lp1 = eng.plan_level(&p1, 2).unwrap();
    assert_eq!(lp1.plan.node_level(node_id), Some(0));
    let r1 = eng
        .render_cached(&p1, &fi, &mut cache, &opts, &NoMonitor)
        .unwrap();
    assert!(!image_of(&r1.outputs[0].value).px.is_zero_tile(0, 0));
    assert!(image_of(&r1.outputs[0].value).px.is_zero_tile(1, 1));

    // a2 追記（差分の適用が発火して stats.appended == 1 かつ verify_hits 通過）
    sess.commit(
        &eng,
        Edit::AppendItems {
            node: node_id,
            field: "actions".into(),
            items: vec![serde_json::to_value(&a2).unwrap()],
        },
        CommitMode::Step,
    )
    .unwrap();
    let p2 = eng
        .compile_snapshot(sess.current(), &shapes(&blank), Some(&p1))
        .unwrap();
    let r2 = eng
        .render_cached(&p2, &fi, &mut cache, &opts, &NoMonitor)
        .unwrap();
    assert_eq!(r2.stats.appended, 1);
    assert_eq!(r2.stats.verified, 1);
    // 重なった (20,20) は 200 + 100 → 255 飽和
    assert_eq!(read_gray(&image_of(&r2.outputs[0].value).px, 20, 20), 255);

    // 同じ位置を全減算すると Tile::Zero へ再圧縮される（キャッシュ占有 0 B）
    let erase_all = MaskActionList::from(vec![a1, a3]);
    let eg = multi_node_graph("mask.paint", 1, json!({ "actions": erase_all }), 1).unwrap();
    let ep = eng.compile(&eg, &shapes(&blank)).unwrap();
    let mut ecache = NodeCache::new(8 << 20);
    let erased = eng
        .render_cached(&ep, &fi, &mut ecache, &RenderOptions::default(), &NoMonitor)
        .unwrap();
    assert!(image_of(&erased.outputs[0].value).px.is_zero_tile(0, 0));
    assert_eq!(ecache.bytes(), 0);
}

// =========================================================================
// 4. mask.combine v1：整数式・Gray8+Gray16 昇格・異サイズ・タイル共有
// =========================================================================

#[test]
fn e69_mask_combine_modes_promotion_and_tile_sharing() {
    let eng = engine();
    let a = render_one(
        &eng,
        "mask.shape",
        json!({
            "kind": "rect",
            "rect": { "x": 10 * 256, "y": 10 * 256, "w": 60 * 256, "h": 60 * 256 },
            "antialias": true,
            "format": "gray8"
        }),
        &[gray_image(520, 300, PixelFormat::Gray8, 0)],
    );
    let b = render_one(
        &eng,
        "mask.shape",
        json!({
            "kind": "rect",
            "rect": { "x": 300 * 256, "y": 20 * 256, "w": 40 * 256, "h": 40 * 256 },
            "antialias": true,
            "format": "gray8"
        }),
        &[gray_image(520, 300, PixelFormat::Gray8, 0)],
    );

    // add：タイル (0,0) は b が Zero なので a を共有、タイル (1,0) は a が Zero なので b を共有、(0,1)/(1,1) は Zero
    let added = render_one(
        &eng,
        "mask.combine",
        json!({ "mode": "add" }),
        &[a.clone(), b.clone()],
    );
    let ar = &image_of(&a).px;
    let br = &image_of(&b).px;
    let addr = &image_of(&added).px;
    assert!(addr.shares_tile(ar, 0, 0));
    assert!(addr.shares_tile(br, 1, 0));
    assert!(addr.is_zero_tile(0, 1));
    assert!(addr.is_zero_tile(1, 1));

    // intersect：互いに重ならないので全タイル Zero
    let inter = render_one(
        &eng,
        "mask.combine",
        json!({ "mode": "intersect" }),
        &[a, b],
    );
    let ir = &image_of(&inter).px;
    assert!(ir.is_zero_tile(0, 0) && ir.is_zero_tile(1, 0));

    // Gray8(200) + Gray16(30000) の昇格と異サイズ（b 外は 0）
    let g8 = gray_image(10, 8, PixelFormat::Gray8, 200);
    let g16 = gray_image(4, 5, PixelFormat::Gray16, 30_000);
    let c_add = render_one(
        &eng,
        "mask.combine",
        json!({ "mode": "add" }),
        &[g8.clone(), g16.clone()],
    );
    let c_sub = render_one(
        &eng,
        "mask.combine",
        json!({ "mode": "subtract" }),
        &[g8.clone(), g16.clone()],
    );
    let c_int = render_one(
        &eng,
        "mask.combine",
        json!({ "mode": "intersect" }),
        &[g8, g16],
    );
    let a16 = 200u64 * 257; // 51400
    assert_eq!(image_of(&c_add).px.format(), PixelFormat::Gray16);
    assert_eq!(read_gray(&image_of(&c_add).px, 2, 2), 65_535);
    assert_eq!(read_gray(&image_of(&c_add).px, 8, 6), a16 as u16);
    assert_eq!(read_gray(&image_of(&c_sub).px, 2, 2), (a16 - 30_000) as u16);
    assert_eq!(read_gray(&image_of(&c_sub).px, 8, 6), a16 as u16);
    assert_eq!(
        read_gray(&image_of(&c_int).px, 2, 2),
        round_div_u64(a16 * 30_000, 65_535) as u16
    );
    assert_eq!(read_gray(&image_of(&c_int).px, 8, 6), 0);
}

// =========================================================================
// 5. mask.refine v1：正 8 角形 4 パス単一窓 VHGW・feather・順序・apply_region
// =========================================================================

fn naive_octagon_morph(src: &Raster, morph: i32) -> Vec<u16> {
    let w = src.width() as usize;
    let h = src.height() as usize;
    let (r_hv, r_diag) = morph_steps(morph.unsigned_abs());
    let (r_hv, r_diag) = (r_hv as isize, r_diag as isize);
    let dilate = morph > 0;
    let op = |a: u16, b: u16| if dilate { a.max(b) } else { a.min(b) };
    let mut out = vec![0u16; w * h];
    let sample = |x: isize, y: isize| -> u16 {
        let cx = x.clamp(0, w as isize - 1) as u32;
        let cy = y.clamp(0, h as isize - 1) as u32;
        read_gray(src, cx, cy)
    };
    // 単一入力窓クランプの 4 パス定義そのもの（出力 1 点 (ox, oy) 周囲 [ox-r..=ox+r] × [oy-r..=oy+r] 上の 4 パス合成）
    for oy in 0..h {
        for ox in 0..w {
            let mut acc = if dilate { 0u16 } else { u16::MAX };
            for k4 in -r_diag..=r_diag {
                for k3 in -r_diag..=r_diag {
                    for k2 in -r_hv..=r_hv {
                        for k1 in -r_hv..=r_hv {
                            let sx = ox as isize + k1 + k3 + k4;
                            let sy = oy as isize + k2 + k3 - k4;
                            acc = op(acc, sample(sx, sy));
                        }
                    }
                }
            }
            out[oy * w + ox] = acc;
        }
    }
    out
}

#[test]
fn e69_mask_refine_octagon_vhgw_all_radii_and_region_zero_fallbacks() {
    let eng = engine();

    // 1. 全半径 r = 1..=100 で r_hv >= 1 かつ r_hv + 2*r_diag == r
    for r in 1..=100u32 {
        let (hv, diag) = morph_steps(r);
        assert!(hv >= 1, "r={r} hv={hv}");
        assert_eq!(hv + 2 * diag, r, "r={r} hv={hv} diag={diag}");
    }

    // 2. 素朴 4 重ループ参照との全画素一致（Gray8/Gray16、膨張・収縮、画像四隅含む）
    for fmt in [PixelFormat::Gray8, PixelFormat::Gray16] {
        let noise = InputGen::Noise {
            w: 37,
            h: 29,
            fmt,
            seed: 42,
        }
        .generate()
        .unwrap();
        for morph in [-12, -4, -3, -2, -1, 1, 2, 3, 4, 12] {
            let got = render_one(
                &eng,
                "mask.refine",
                json!({ "morph": morph, "feather": 0.0, "invert": false }),
                std::slice::from_ref(&noise),
            );
            let want = naive_octagon_morph(&image_of(&noise).px, morph);
            let r = &image_of(&got).px;
            for y in 0..29 {
                for x in 0..37 {
                    assert_eq!(
                        read_gray(r, x, y),
                        want[(y * 37 + x) as usize],
                        "fmt={fmt:?} morph={morph} ({x},{y})"
                    );
                }
            }
        }
    }

    // 3. 1 画素インパルスの膨張で全半径パリティ穴なし＆到達半径が厳密に r
    let mut impulse_px = Raster::zeroed(65, 65, PixelFormat::Gray8, None).unwrap();
    impulse_px.try_tile_mut(0, 0).unwrap()[32 * 65 + 32] = 255;
    let impulse = Value::Image(Arc::new(Image {
        px: impulse_px,
        meta: ImageMeta::default(),
    }));
    for r in [1i32, 2, 3, 4, 5, 10, 25] {
        let got = render_one(
            &eng,
            "mask.refine",
            json!({ "morph": r, "feather": 0.0, "invert": false }),
            std::slice::from_ref(&impulse),
        );
        let gr = &image_of(&got).px;
        // 中心から十字方向 ±r は 255、±(r+1) は 0、内部は連結で穴なし
        assert_eq!(read_gray(gr, (32 + r) as u32, 32), 255, "r={r}");
        assert_eq!(read_gray(gr, (32 - r) as u32, 32), 255, "r={r}");
        assert_eq!(read_gray(gr, 32, (32 + r) as u32), 255, "r={r}");
        assert_eq!(read_gray(gr, 32, (32 - r) as u32), 255, "r={r}");
        assert_eq!(read_gray(gr, (32 + r + 1) as u32, 32), 0, "r={r}");
        // 各行で非ゼロ区間が単一連続（市松穴あきゼロ）
        for y in 0..65 {
            let mut transitions = 0;
            let mut prev = false;
            for x in 0..65 {
                let on = read_gray(gr, x, y) > 0;
                if on != prev {
                    transitions += 1;
                    prev = on;
                }
            }
            assert!(transitions <= 2, "r={r} y={y} transitions={transitions}");
        }
    }

    // 4. 順序凍結（morph → feather → invert）＆ 併用時 apply_region で fallbacks == 0
    let big = InputGen::Noise {
        w: 520,
        h: 300,
        fmt: PixelFormat::Gray8,
        seed: 77,
    }
    .generate()
    .unwrap();
    let combined_g = multi_node_graph(
        "mask.refine",
        1,
        json!({ "morph": 6, "feather": 4.5, "invert": true }),
        1,
    )
    .unwrap();
    let combined_plan = eng.compile(&combined_g, &shapes(&big)).unwrap();
    let full = eng
        .render(&combined_plan, &plain(big.clone()), &NoMonitor)
        .unwrap();

    // 3 段階に手動分解した結果とビット完全一致
    let step1 = render_one(
        &eng,
        "mask.refine",
        json!({ "morph": 6, "feather": 0.0, "invert": false }),
        std::slice::from_ref(&big),
    );
    let step2 = render_one(
        &eng,
        "mask.refine",
        json!({ "morph": 0, "feather": 4.5, "invert": false }),
        &[step1],
    );
    let step3 = render_one(
        &eng,
        "mask.refine",
        json!({ "morph": 0, "feather": 0.0, "invert": true }),
        &[step2],
    );
    assert_eq!(full.outputs[0].digest, step3.digest().unwrap());

    // タイル境界をまたぐ小領域描画で fallbacks == 0 かつ全体描画と一致
    let area = Area::rect(0, IRect::new(240, 240, 40, 40));
    let reg = eng
        .render_area(
            &combined_plan,
            &fin(big),
            &mut NodeCache::new(0),
            &AreaRequest {
                output: OutputId(0),
                area: area.clone(),
            },
            None,
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(
        reg.stats.fallbacks, 0,
        "morph+feather で Hole フォールバックしてはいけない"
    );
    check_region(&reg.value, &full.outputs[0].value, &area).unwrap();

    // 4 タイル幅（800×300）で tile(1,0) のみ要求：tile(3,0) が穴でも外周タイル部分計算が穴を踏まない（fallbacks == 0）
    let wide = InputGen::Noise {
        w: 800,
        h: 300,
        fmt: PixelFormat::Gray8,
        seed: 78,
    }
    .generate()
    .unwrap();
    let mut wg = Graph::new_single();
    let w_inv = push_node(
        &mut wg,
        "adjust.invert",
        json!({}),
        vec![PortRef::Input { id: InputId(0) }],
    );
    let w_ref = push_node(
        &mut wg,
        "mask.refine",
        json!({ "morph": 5, "feather": 4.0, "invert": false }),
        vec![PortRef::Node { id: w_inv }],
    );
    wg.outputs[0].from = PortRef::Node { id: w_ref };
    let w_plan = eng.compile(&wg, &shapes(&wide)).unwrap();
    let w_full = eng
        .render(&w_plan, &plain(wide.clone()), &NoMonitor)
        .unwrap();
    let w_area = Area::rect(0, IRect::new(260, 10, 240, 200));
    let w_reg = eng
        .render_area(
            &w_plan,
            &fin(wide),
            &mut NodeCache::new(0),
            &AreaRequest {
                output: OutputId(0),
                area: w_area.clone(),
            },
            None,
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(
        w_reg.stats.fallbacks, 0,
        "外周タイル計算が隣接外の穴を踏んではいけない"
    );
    check_region(&w_reg.value, &w_full.outputs[0].value, &w_area).unwrap();

    // 5. 恒等 (0, 0.0, false) はゼロコピー共有
    let small = InputGen::Noise {
        w: 64,
        h: 64,
        fmt: PixelFormat::Gray16,
        seed: 9,
    }
    .generate()
    .unwrap();
    let ident = render_one(
        &eng,
        "mask.refine",
        json!({ "morph": 0, "feather": 0.0, "invert": false }),
        std::slice::from_ref(&small),
    );
    assert!(image_of(&ident).px.shares_tile(&image_of(&small).px, 0, 0));

    // 6. 疎マスクへの feather で遠方タイルが Tile::Zero のまま保たれる
    let sparse_in = render_one(
        &eng,
        "mask.shape",
        json!({
            "kind": "rect",
            "rect": { "x": 10 * 256, "y": 10 * 256, "w": 30 * 256, "h": 30 * 256 },
            "antialias": true
        }),
        &[gray_image(800, 800, PixelFormat::Gray8, 0)],
    );
    let feathered = render_one(
        &eng,
        "mask.refine",
        json!({ "morph": 3, "feather": 5.0, "invert": false }),
        &[sparse_in],
    );
    let fr = &image_of(&feathered).px;
    assert!(!fr.is_zero_tile(0, 0));
    assert!(fr.is_zero_tile(2, 2));
    assert!(fr.is_zero_tile(3, 3));

    // 7. BlurSpace::Encoded（ガンマ復号せず線形平均）：左半分 0・右半分 255 の境はぼかし後 ~128（sRGB 線形光なら ~186）
    let half = render_one(
        &eng,
        "mask.shape",
        json!({
            "kind": "rect",
            "rect": { "x": 32 * 256, "y": 0, "w": 32 * 256, "h": 64 * 256 },
            "antialias": true
        }),
        &[gray_image(64, 64, PixelFormat::Gray8, 0)],
    );
    let blur_half = render_one(
        &eng,
        "mask.refine",
        json!({ "morph": 0, "feather": 4.0, "invert": false }),
        &[half],
    );
    let mid_left = read_gray(&image_of(&blur_half).px, 31, 32);
    let mid_right = read_gray(&image_of(&blur_half).px, 32, 32);
    assert!(
        (110..=145).contains(&mid_left) && (110..=145).contains(&mid_right),
        "BlurSpace::Encoded の 50% 境界は 128 付近になるはず: {mid_left}, {mid_right}"
    );

    // 8. 最大半径 morph = ±100 と 1×1 画像、全ゼロ＋feather＋invert=true
    let tiny = gray_image(1, 1, PixelFormat::Gray8, 123);
    let t_dil = render_one(
        &eng,
        "mask.refine",
        json!({ "morph": 100, "feather": 0.0, "invert": false }),
        std::slice::from_ref(&tiny),
    );
    assert_eq!(read_gray(&image_of(&t_dil).px, 0, 0), 123);
    let t_ero = render_one(
        &eng,
        "mask.refine",
        json!({ "morph": -100, "feather": 0.0, "invert": false }),
        &[tiny],
    );
    assert_eq!(read_gray(&image_of(&t_ero).px, 0, 0), 123);

    let all_zero = gray_image(300, 300, PixelFormat::Gray8, 0);
    let inv_zero = render_one(
        &eng,
        "mask.refine",
        json!({ "morph": 0, "feather": 3.0, "invert": true }),
        &[all_zero],
    );
    assert_eq!(read_gray(&image_of(&inv_zero).px, 0, 0), 255);
    assert_eq!(read_gray(&image_of(&inv_zero).px, 299, 299), 255);
}

#[test]
fn e69_render_area_caches_mask_paint_under_partial_spine_and_prunes_dead_spine_in_plan_level() {
    let eng = engine();
    let img = InputGen::Noise {
        w: 600,
        h: 400,
        fmt: PixelFormat::Rgb8,
        seed: 55,
    }
    .generate()
    .unwrap();
    let fi = fin(img.clone());

    // 1. 部分範囲描画（render_area）：メインチェーン exp が部分タイルのみでも mask.shape + mask.paint が fallbacks == 0 で Exact キャッシュされる
    let mut g = Graph::new_single();
    let exp = push_node(
        &mut g,
        "adjust.exposure",
        json!({ "ev": 0.4 }),
        vec![PortRef::Input { id: InputId(0) }],
    );
    let top = push_node(
        &mut g,
        "adjust.exposure",
        json!({ "ev": 1.0 }),
        vec![PortRef::Node { id: exp }],
    );
    let shp = push_node(
        &mut g,
        "mask.shape",
        json!({ "kind": "empty" }),
        vec![PortRef::Node { id: exp }],
    );
    let paint = push_node(
        &mut g,
        "mask.paint",
        json!({
            "actions": [{
                "mode": "add",
                "value": 255,
                "brush": { "shape": "circle", "size": 11 },
                "points": PointList(vec![IPoint { x: 20, y: 20 }, IPoint { x: 80, y: 80 }]),
            }]
        }),
        vec![PortRef::Node { id: shp }],
    );
    let blend = push_node(
        &mut g,
        "layer.blend",
        json!({ "mode": "normal", "opacity": 1.0, "offset": { "x": 0, "y": 0 } }),
        vec![
            PortRef::Node { id: exp },
            PortRef::Node { id: top },
            PortRef::Node { id: paint },
        ],
    );
    g.outputs[0].from = PortRef::Node { id: blend };
    let plan = eng.compile(&g, &shapes(&img)).unwrap();
    let full = eng.render(&plan, &plain(img.clone()), &NoMonitor).unwrap();

    let mut cache = NodeCache::new(64 << 20);
    let area1 = Area::rect(0, IRect::new(0, 0, 100, 100));
    let r1 = eng
        .render_area(
            &plan,
            &fi,
            &mut cache,
            &AreaRequest {
                output: OutputId(0),
                area: area1.clone(),
            },
            None,
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(r1.stats.fallbacks, 0);
    check_region(&r1.value, &full.outputs[0].value, &area1).unwrap();

    // 2 回目のパン（別タイル）：mask.paint は 1 回目で Exact キャッシュ済みなのでヒットする
    let area2 = Area::rect(0, IRect::new(300, 0, 100, 100));
    let r2 = eng
        .render_area(
            &plan,
            &fi,
            &mut cache,
            &AreaRequest {
                output: OutputId(0),
                area: area2.clone(),
            },
            None,
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(r2.stats.fallbacks, 0);
    assert!(
        r2.stats.hits >= 1,
        "mask.paint が Exact キャッシュにヒットするはず"
    );
    check_region(&r2.value, &full.outputs[0].value, &area2).unwrap();

    // 2. exp が mask.shape(empty) → mask.paint のためだけに存在する場合、plan_level が不要な exp と継ぎ目を剪定する
    let mut g_only = Graph::new_single();
    let exp2 = push_node(
        &mut g_only,
        "adjust.exposure",
        json!({ "ev": 0.3 }),
        vec![PortRef::Input { id: InputId(0) }],
    );
    let shp2 = push_node(
        &mut g_only,
        "mask.shape",
        json!({ "kind": "empty" }),
        vec![PortRef::Node { id: exp2 }],
    );
    let paint2 = push_node(
        &mut g_only,
        "mask.paint",
        json!({
            "actions": [{
                "mode": "add",
                "value": 200,
                "brush": { "shape": "square", "size": 5 },
                "points": PointList(vec![IPoint { x: 10, y: 10 }]),
            }]
        }),
        vec![PortRef::Node { id: shp2 }],
    );
    g_only.outputs[0].from = PortRef::Node { id: paint2 };
    let p_only = eng.compile(&g_only, &shapes(&img)).unwrap();
    let lp_only = eng.plan_level(&p_only, 2).unwrap();
    assert!(lp_only.fallback.is_none());
    assert!(
        lp_only.plan.node_op_id(exp2).is_none(),
        "未到達のメインチェーンノードは剪定される"
    );
    assert_eq!(lp_only.seam, Some(paint2));
    assert_eq!(lp_only.seams.len(), 1);

    // 3. FixedPath のサブパス上限（1,024）・総頂点数上限（262,144）の拒否
    let too_many_subpaths: Vec<FixedPointList> = (0..1025)
        .map(|_| FixedPointList(vec![IPoint { x: 0, y: 0 }]))
        .collect();
    let g_sub = multi_node_graph(
        "mask.shape",
        1,
        json!({ "kind": "path", "path": too_many_subpaths }),
        1,
    )
    .unwrap();
    assert_eq!(
        eng.compile(&g_sub, &shapes(&img)).err().unwrap().0[0].code,
        IssueCode::OutOfRange
    );

    // 2 サブパス合計で 262,145 頂点（各サブパスは上限内だが総計で超過）
    let half_verts = FixedPointList(vec![IPoint { x: 0, y: 0 }; 131_073]);
    let g_verts = multi_node_graph(
        "mask.shape",
        1,
        json!({ "kind": "path", "path": [half_verts.clone(), half_verts] }),
        1,
    )
    .unwrap();
    assert_eq!(
        eng.compile(&g_verts, &shapes(&img)).err().unwrap().0[0].code,
        IssueCode::TooLarge
    );
}

/// ダミーの `Reach::Empty` 操作（穴タイルを読んだ際に `draw_miss` が汚染された値をキャッシュへ入れない回帰試験）。
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BogusEmptyParams {}

impl kura_engine::op::OpParams for BogusEmptyParams {
    fn schema() -> kura_engine::op::ParamSchema {
        kura_engine::op::ParamSchema { params: Vec::new() }
    }
}

struct BogusEmptyRead;

impl kura_engine::op::Op for BogusEmptyRead {
    const ID: &'static str = "test.bogus_empty_read";
    const VERSION: u16 = 1;
    type Params = BogusEmptyParams;

    fn signature() -> kura_engine::op::Signature {
        const INS: &[kura_engine::op::PortSpec] = &[kura_engine::op::PortSpec {
            name: "in",
            accepts: &[kura_engine::shape::ValueKind::Image],
            optional: false,
        }];
        kura_engine::op::Signature {
            inputs: INS,
            lift: kura_engine::op::Lift::None,
            numeric: kura_engine::op::Numeric::Exact,
            meta: kura_engine::op::MetaAccess::Write,
        }
    }

    fn infer(
        _p: &Self::Params,
        inputs: &[Shape],
        _cx: &kura_engine::op::InferCx<'_>,
    ) -> Result<kura_engine::op::Inferred, kura_engine::Issues> {
        let Shape::Image { w, h, .. } = inputs[0] else {
            return Err(kura_engine::Issues::none());
        };
        Ok(kura_engine::op::Inferred {
            shape: Shape::Image {
                w,
                h,
                fmt: PixelFormat::Gray8,
            },
            space: kura_engine::mapping::SpaceMap::Identity,
            time: kura_engine::mapping::TimeMap::Identity,
            cost: 1,
        })
    }

    const REGION: bool = true;

    fn reach(_p: &Self::Params, _inputs: &[Shape]) -> Reach {
        // 不正な宣言：実際には入力のタイル (1, 0) を読む
        Reach::Empty
    }

    fn apply_region(
        p: &Self::Params,
        inputs: &[&Value],
        _tiles: &kura_engine::render::region::FrameTiles,
        _base: Option<&Value>,
        cx: &mut kura_engine::op::ApplyCx<'_>,
    ) -> Option<Result<kura_engine::op::Applied, kura_engine::EngineError>> {
        Some(Self::apply(p, inputs, cx))
    }

    fn apply(
        _p: &Self::Params,
        inputs: &[&Value],
        _cx: &mut kura_engine::op::ApplyCx<'_>,
    ) -> Result<kura_engine::op::Applied, kura_engine::EngineError> {
        let Value::Image(img) = inputs[0] else {
            return Err(kura_engine::EngineError::Internal("image expected".into()));
        };
        let sample = img.px.tile(1, 0)[0];
        let px = Raster::filled(
            img.px.width(),
            img.px.height(),
            PixelFormat::Gray8,
            None,
            &[sample],
        )?;
        Ok(kura_engine::op::Applied::value(Value::Image(Arc::new(
            Image {
                px,
                meta: ImageMeta::default(),
            },
        ))))
    }

    fn examples() -> Vec<kura_engine::op::Example<Self::Params>> {
        vec![]
    }
}

/// C1 回帰：`Reach::Empty` 確定形ポート経由で未完成の入力を受けた操作が穴タイルを読んだ場合、
/// `draw_miss` は汚染値をキャッシュへ登録せず、`PassError::Hole` の全体リトライと後続 `render_cached` が正しい値を返す。
#[test]
fn e69_bogus_empty_reach_hole_read_never_pollutes_cache() {
    let mut reg = kura_engine::ops::registry().unwrap();
    reg.add_current::<BogusEmptyRead>().unwrap();
    let eng = Engine::with_registry(reg, kura_engine::Limits::default());

    // タイル (1, 0) に非ゼロ画素（200）を持つ 600x300 画像
    let src = Value::Image(Arc::new(Image {
        px: Raster::filled(600, 300, PixelFormat::Rgb8, None, &[200, 100, 50]).unwrap(),
        meta: ImageMeta::default(),
    }));
    let mut g = Graph::new_single();
    let exp = push_node(
        &mut g,
        "adjust.exposure",
        json!({ "ev": 0.5 }),
        vec![PortRef::Input { id: InputId(0) }],
    );
    let bogus = push_node(
        &mut g,
        "test.bogus_empty_read",
        json!({}),
        vec![PortRef::Node { id: exp }],
    );
    // REGION = false の mask.paint を後ろに置くと、region_needs は bogus へ Area::All を要求し、
    // bogus (REGION = true, Reach::Empty) は exp へ Area::Empty を伝えるため、exp はタイル (0, 0)
    // のみ部分描画され、bogus は whole=true で draw_miss に入って穴タイル (1, 0) を読む。
    let paint = push_node(
        &mut g,
        "mask.paint",
        json!({ "actions": [] }),
        vec![PortRef::Node { id: bogus }],
    );
    let top = push_node(
        &mut g,
        "image.blank",
        json!({ "width": 600, "height": 300, "format": "rgba8", "color": [10, 20, 240, 255] }),
        vec![],
    );
    let blend = push_node(
        &mut g,
        "layer.blend",
        json!({ "mode": "normal", "opacity": 1.0 }),
        vec![
            PortRef::Node { id: exp },
            PortRef::Node { id: top },
            PortRef::Node { id: paint },
        ],
    );
    g.outputs[0].from = PortRef::Node { id: blend };

    let plan = eng.compile(&g, &shapes(&src)).unwrap();
    let full = eng.render(&plan, &plain(src.clone()), &NoMonitor).unwrap();

    // タイル (0, 0) のみ要求すると exp はタイル (1, 0) を穴のままにする → bogus が穴を読む →
    // draw_miss が汚染値をキャッシュに入れず、PassError::Hole の全体描画リトライで正しい値になる
    let mut cache = NodeCache::new(64 * 1024 * 1024);
    let fi = fin(src.clone());
    let area = Area::rect(0, IRect::new(0, 0, 100, 100));
    let res = eng
        .render_area(
            &plan,
            &fi,
            &mut cache,
            &AreaRequest {
                output: OutputId(0),
                area: area.clone(),
            },
            None,
            &NoMonitor,
        )
        .unwrap();
    assert!(
        res.stats.fallbacks >= 1,
        "穴タイル読み出しで全体描画リトライが発生するはず"
    );
    check_region(&res.value, &full.outputs[0].value, &area).unwrap();

    // 後続の render_cached (verify_hits: true) でもキャッシュ汚染ゼロで完全一致
    let cached = eng
        .render_cached(
            &plan,
            &fi,
            &mut cache,
            &RenderOptions {
                digests: true,
                verify_hits: true,
                ..RenderOptions::default()
            },
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(
        cached.outputs[0].value.digest().unwrap(),
        full.outputs[0].value.digest().unwrap()
    );
}

/// M1 回帰：`mask.shape(kind = "path")` が頂点数に応じた `work_bytes` を申告し、`Engine::estimate` に計上されること、
/// および狭予算では確保前に `EngineError::Limit` で安全拒否されること。
#[test]
fn e69_mask_shape_path_declares_work_bytes_and_estimates_safely() {
    let eng = engine();
    let base = Value::Image(Arc::new(Image {
        px: Raster::zeroed(64, 64, PixelFormat::Rgb8, None).unwrap(),
        meta: ImageMeta::default(),
    }));

    // empty / rect / ellipse は work_bytes == 0、path は頂点数に応じて増加
    let g_rect = multi_node_graph(
        "mask.shape",
        1,
        json!({ "kind": "rect", "rect": { "x": 0, "y": 0, "w": 2560, "h": 2560 } }),
        1,
    )
    .unwrap();
    let p_rect = eng.compile(&g_rect, &shapes(&base)).unwrap();
    let e_rect = eng
        .estimate(
            &p_rect,
            &kura_engine::render::estimate::EstimateSpec::new(3),
            None,
        )
        .unwrap();

    // 4,000 頂点の星形パス（shared ≈ 160 KiB, per_task ≈ 112 KiB/スレッド）
    let mut pts = Vec::with_capacity(4_000);
    for i in 0..4_000i64 {
        let r = if i % 2 == 0 { 256 * 28 } else { 256 * 12 };
        let x = 256 * 32 + ((i * 37) % (2 * r)) - r;
        let y = 256 * 32 + ((i * 53) % (2 * r)) - r;
        pts.push(IPoint { x, y });
    }
    let g_path = multi_node_graph(
        "mask.shape",
        1,
        json!({ "kind": "path", "path": [FixedPointList(pts)] }),
        1,
    )
    .unwrap();
    let p_path = eng.compile(&g_path, &shapes(&base)).unwrap();
    let spec_3 = kura_engine::render::estimate::EstimateSpec::new(3);
    let spec_1 = kura_engine::render::estimate::EstimateSpec::new(1);
    let e_path_1 = eng.estimate(&p_path, &spec_1, None).unwrap();
    let e_path_3 = eng.estimate(&p_path, &spec_3, None).unwrap();
    assert!(
        e_path_1.peak > e_rect.peak + 200_000,
        "4,000 頂点パスの work_bytes が見積もりに計上されるはず（rect={} vs path1={}）",
        e_rect.peak,
        e_path_1.peak
    );
    assert!(
        e_path_3.peak > e_path_1.peak + 150_000,
        "per_task 作業領域がスレッド数に応じて増えるはず（1t={} vs 3t={}）",
        e_path_1.peak,
        e_path_3.peak
    );

    // 見積もり未満の狭い予算では `admit` が確保前に `EngineError::Limit` で安全拒否する
    let tight_budget = kura_engine::budget::MemoryBudget::new(e_rect.peak + 64 * 1024);
    let err = eng
        .admit(
            &p_path,
            &spec_3,
            &tight_budget,
            kura_engine::budget::Class::Interactive,
            &NoMonitor,
        )
        .unwrap_err();
    assert!(
        matches!(err, kura_engine::EngineError::Limit(_)),
        "狭予算で Limit が返るはず: {err:?}"
    );
}

/// M2 回帰：大きな `feather` ＋ `morph` の 4 タイル幅部分描画で、ハロータイル重複排除後も `render` と完全ビット一致し `fallbacks == 0`。
#[test]
fn e69_mask_refine_large_feather_halo_dedup_matches_full() {
    let eng = engine();
    // 1024×768（4×3 タイル）、feather = 80.0（blur_reach = 240 px）＋ morph = 10
    let src = InputGen::Noise {
        w: 1024,
        h: 768,
        fmt: PixelFormat::Gray8,
        seed: 707,
    }
    .generate()
    .unwrap();
    let g = multi_node_graph(
        "mask.refine",
        1,
        json!({ "morph": 10, "feather": 80.0, "invert": false }),
        1,
    )
    .unwrap();
    let plan = eng.compile(&g, &shapes(&src)).unwrap();
    let full = eng.render(&plan, &plain(src.clone()), &NoMonitor).unwrap();

    // 2×2 の隣接タイル群を要求して複数ハロータイル（全面一致＋部分重なり両方）を通す
    let mut cache = NodeCache::new(0);
    let fi = fin(src);
    let area = Area::rect(0, IRect::new(260, 260, 240, 240));
    let part = eng
        .render_area(
            &plan,
            &fi,
            &mut cache,
            &AreaRequest {
                output: OutputId(0),
                area: area.clone(),
            },
            None,
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(part.stats.fallbacks, 0);
    check_region(&part.value, &full.outputs[0].value, &area).unwrap();
}
