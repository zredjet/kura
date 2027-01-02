//! M20 段 3 受け入れテスト（docs/editing.md §20.3・§17 E65）：
//! 分岐 DAG に対する `Engine::plan_level`（2 パス `full_set`・共有 `Downscale` 継ぎ目・
//! 非衝突合成 ID `MAX_USER_NODE_ID`・複数継ぎ目差分再縮小の独立性・ブランチ別 `Indexed8`・ランダム DAG 決定性）。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;

use kura_engine::doc::{
    self, DecodeOptions, Graph, InputId, InputRole, InputSlot, MAX_USER_NODE_ID, Node, NodeId,
    OutputId, PortRef,
};
use kura_engine::error::EngineError;
use kura_engine::geom::{IPoint, IRect};
use kura_engine::paint::{Blend, Brush, BrushShape, PaintAction, PaintColor, PointList, Tool};
use kura_engine::render::area::{AreaRequest, SpoitAt};
use kura_engine::render::cache::{FingerprintedInput, NodeCache, RenderOptions};
use kura_engine::render::preview::{LevelFallback, MAX_LEVEL, SEAM_NODE, downscale};
use kura_engine::render::region::Area;
use kura_engine::render::{Engine, InputValue};
use kura_engine::session::{CommitMode, Edit, EditSession, HistoryLimits};
use kura_engine::shape::Shape;
use kura_engine::testgen::InputGen;
use kura_engine::value::{Image, ImageMeta, Palette, PixelFormat, Raster};
use kura_engine::{Digest, NoMonitor, Value, determinism};
use kura_test_support::testing::preview::{LevelCounts, check_levels};
use kura_test_support::testing::region::{below, random_dag};
use serde_json::json;

fn engine() -> Engine {
    Engine::new().unwrap()
}

fn pool(threads: usize) -> rayon::ThreadPool {
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .unwrap()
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

fn add_fixed_input(g: &mut Graph, id: u16) -> InputId {
    let input_id = InputId(id);
    g.inputs.push(InputSlot {
        id: input_id,
        role: InputRole::Fixed {
            hash: Digest([id as u8; 32]),
        },
        decode: DecodeOptions::default(),
    });
    input_id
}

fn photo_value(w: u32, h: u32, fmt: PixelFormat, seed: u8) -> Value {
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
                        out[off + 3] = 220;
                    }
                    PixelFormat::Gray8 => {
                        out[off] = if (x as i64 - i64::from(w) / 2).abs() < i64::from(w) / 3 {
                            210
                        } else {
                            40
                        };
                    }
                    _ => unreachable!("unused format in photo_value"),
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

fn indexed_sticker(w: u32, h: u32) -> Value {
    let pal = Palette {
        colors: vec![
            [0, 0, 0, 0],
            [240, 40, 30, 255],
            [30, 200, 80, 255],
            [40, 90, 245, 255],
        ],
    };
    let mut rows = vec![0u8; w as usize * h as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = if x < 4 || y < 4 || x >= w - 4 || y >= h - 4 {
                0
            } else if x < w / 2 {
                1
            } else if y < h / 2 {
                2
            } else {
                3
            };
            rows[(y * w + x) as usize] = idx;
        }
    }
    let px = Raster::from_rows(w, h, PixelFormat::Indexed8, Some(pal), &rows).unwrap();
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

fn make_inputs(
    pairs: &[(InputId, Value, u8)],
) -> (
    BTreeMap<InputId, Shape>,
    BTreeMap<InputId, FingerprintedInput>,
    BTreeMap<InputId, InputValue>,
) {
    let mut shapes = BTreeMap::new();
    let mut fin = BTreeMap::new();
    let mut plain = BTreeMap::new();
    for (id, v, tag) in pairs {
        let src = Digest([*tag; 32]);
        shapes.insert(*id, v.shape());
        fin.insert(*id, FingerprintedInput::new(v.clone(), src).unwrap());
        plain.insert(
            *id,
            InputValue {
                value: v.clone(),
                source: src,
            },
        );
    }
    (shapes, fin, plain)
}

fn image_of(v: &Value) -> &Image {
    match v {
        Value::Image(img) => img,
        _ => panic!("画像ではありません"),
    }
}

fn mean_abs_diff(a: &Raster, b: &Raster) -> f64 {
    assert_eq!(a.width(), b.width());
    assert_eq!(a.height(), b.height());
    assert_eq!(a.format(), b.format());
    let ra = a.to_rows().unwrap();
    let rb = b.to_rows().unwrap();
    let sum: u64 = ra
        .iter()
        .zip(&rb)
        .map(|(&x, &y)| u64::from(x.abs_diff(y)))
        .sum();
    sum as f64 / ra.len().max(1) as f64
}

/// E65-1：多段メインチェーン＋複数枝（`image.blank` 疎枝・複数入力 `Input(0)`/`Input(1)`/`Input(2)`・`offset` 付き
/// `layer.blend`・任意 `mask`・`gaussian_blur`・`image.rotate`）のレベル 1〜3 がフォールバックせず計画・描画でき、
/// 1/3/16 スレッドで決定的、等倍縮小と近く、レベル 0＝`render` 一致、保存／スポイト／ダイジェスト経路はレベルの計画を拒否する。
/// また 0 入力 `image.blank` のみの文書でも `Downscale` 継ぎ目 0 個でレベル 1〜3 が通る。
#[test]
fn e65_branching_dag_preview_levels_deterministic_and_approximate() {
    let engine = engine();
    let bg = photo_value(640, 480, PixelFormat::Rgb8, 17);
    let sticker = photo_value(160, 120, PixelFormat::Rgba8, 91);
    let mask = photo_value(320, 240, PixelFormat::Gray8, 0);

    let mut g = Graph::new_single();
    let in1 = add_fixed_input(&mut g, 1);
    let in2 = add_fixed_input(&mut g, 2);

    let spine = push_node(
        &mut g,
        "adjust.exposure",
        1,
        json!({"ev": 0.35}),
        vec![PortRef::Input { id: InputId(0) }],
        1,
    );
    let blank = push_node(
        &mut g,
        "image.blank",
        1,
        json!({"width": 640, "height": 480, "format": "rgba8", "color": [0, 0, 0, 0]}),
        vec![],
        2,
    );
    let painted = push_node(
        &mut g,
        "paint.actions",
        1,
        json!({"actions": [stroke(&[(80, 60), (260, 200)], 16, [240, 60, 40, 255])]}),
        vec![PortRef::Node { id: blank }],
        3,
    );
    let blurred = push_node(
        &mut g,
        "filter.gaussian_blur",
        1,
        json!({"radius": 4.0}),
        vec![PortRef::Node { id: painted }],
        4,
    );
    let blend1 = push_node(
        &mut g,
        "layer.blend",
        1,
        json!({"mode": "normal", "opacity": 0.8, "offset": {"x": 0, "y": 0}}),
        vec![PortRef::Node { id: spine }, PortRef::Node { id: blurred }],
        5,
    );
    let rot_sticker = push_node(
        &mut g,
        "image.rotate",
        1,
        json!({"angle": 12.0, "canvas": "expand", "filter": "bilinear"}),
        vec![PortRef::Input { id: in1 }],
        6,
    );
    let blend2 = push_node(
        &mut g,
        "layer.blend",
        1,
        json!({"mode": "normal", "opacity": 0.75, "offset": {"x": 120, "y": 80}}),
        vec![
            PortRef::Node { id: blend1 },
            PortRef::Node { id: rot_sticker },
            PortRef::Input { id: in2 },
        ],
        7,
    );
    g.outputs[0].from = PortRef::Node { id: blend2 };

    let (shapes, fin, plain) =
        make_inputs(&[(InputId(0), bg, 1), (in1, sticker, 2), (in2, mask, 3)]);
    let plan = engine.compile(&g, &shapes).unwrap();
    let full = engine.render(&plan, &plain, &NoMonitor).unwrap();

    // レベル 0 は render とビット一致
    let lp0 = engine.plan_level(&plan, 0).unwrap();
    assert_eq!((lp0.plan.level(), lp0.fallback, lp0.seam), (0, None, None));
    assert!(lp0.seams.is_empty());
    let full0 = engine.render(&lp0.plan, &plain, &NoMonitor).unwrap();
    assert_eq!(full0.outputs[0].digest, full.outputs[0].digest);

    // レベル 1〜3：フォールバックなし・複数継ぎ目・スレッド非依存・等倍縮小に近似・保存/スポイト/ダイジェスト拒否
    for level in 1..=MAX_LEVEL {
        let lp = engine.plan_level(&plan, level).unwrap();
        assert_eq!(lp.fallback, None, "level={level}");
        assert_eq!(lp.plan.level(), level, "level={level}");
        // Input(0), painted(FullOnly), Input(1), Input(2) の 4 境界継ぎ目
        assert_eq!(lp.seams.len(), 4, "level={level} seams={:?}", lp.seams);
        assert_eq!(lp.plan.seam_node_ids().len(), 4, "level={level}");

        // 保存・スポイト・ダイジェスト拒否
        assert!(matches!(
            engine.render(&lp.plan, &plain, &NoMonitor),
            Err(EngineError::Unsupported(_))
        ));
        let mut cache = NodeCache::new(1 << 30);
        assert!(matches!(
            engine.render_cached(
                &lp.plan,
                &fin,
                &mut cache,
                &RenderOptions {
                    digests: true,
                    ..Default::default()
                },
                &NoMonitor,
            ),
            Err(EngineError::Unsupported(_))
        ));
        assert!(matches!(
            engine.spoit(
                &lp.plan,
                &fin,
                &mut cache,
                &SpoitAt {
                    output: OutputId(0),
                    frame: 0,
                    x: 10,
                    y: 10,
                },
                &NoMonitor,
            ),
            Err(EngineError::Unsupported(_))
        ));

        let mut digests = Vec::new();
        let mut out_val = None;
        for threads in [1, 3, 16] {
            let (cached, area_val) = pool(threads).install(|| {
                let mut c1 = NodeCache::new(1 << 30);
                let r = engine
                    .render_cached(
                        &lp.plan,
                        &fin,
                        &mut c1,
                        &RenderOptions::default(),
                        &NoMonitor,
                    )
                    .unwrap();
                let mut c2 = NodeCache::new(1 << 30);
                let req = AreaRequest {
                    output: OutputId(0),
                    area: Area::rect(0, IRect::new(16, 12, 48, 36)),
                };
                let ar = engine
                    .render_area(&lp.plan, &fin, &mut c2, &req, None, &NoMonitor)
                    .unwrap();
                assert_eq!(ar.stats.fallbacks, 0);
                assert!(ar.value.exact().is_none());
                (r.outputs[0].value.clone(), ar.value)
            });
            let r = IRect::new(16, 12, 48, 36);
            let bpp = image_of(&cached).px.bpp();
            let mut want = vec![0u8; 48 * 36 * bpp];
            let mut got = vec![0u8; 48 * 36 * bpp];
            image_of(&cached).px.read_rect(r, &mut want).unwrap();
            area_val.read_rect(0, r, &mut got).unwrap();
            assert_eq!(got, want, "level={level} threads={threads}");
            digests.push(cached.digest().unwrap());
            out_val = Some(cached);
        }
        assert!(digests.windows(2).all(|w| w[0] == w[1]), "level={level}");
        let approx_ref = downscale(
            &image_of(&full.outputs[0].value).px,
            level,
            &NoMonitor,
            None,
        )
        .unwrap();
        let diff = mean_abs_diff(&image_of(out_val.as_ref().unwrap()).px, &approx_ref);
        assert!(diff < 8.0, "level={level} diff={diff}");
    }

    // 0 入力 image.blank のみの文書：Downscale 継ぎ目 0 個でレベル 1〜3 が通る
    let mut blank_only = Graph::new_single();
    let b = push_node(
        &mut blank_only,
        "image.blank",
        1,
        json!({"width": 400, "height": 300, "format": "rgba8", "color": [10, 80, 160, 255]}),
        vec![],
        10,
    );
    blank_only.outputs[0].from = PortRef::Node { id: b };
    let dummy_bg = photo_value(16, 16, PixelFormat::Rgb8, 1);
    let (b_shapes, b_fin, _) = make_inputs(&[(InputId(0), dummy_bg, 9)]);
    let b_plan = engine.compile(&blank_only, &b_shapes).unwrap();
    for level in 1..=MAX_LEVEL {
        let lp = engine.plan_level(&b_plan, level).unwrap();
        assert_eq!((lp.fallback, lp.seam, lp.plan.level()), (None, None, level));
        assert!(lp.seams.is_empty(), "0 入力 blank のみなら継ぎ目 0 個");
        assert!(lp.plan.seam_node_ids().is_empty());
        let mut cache = NodeCache::new(1 << 30);
        let r = engine
            .render_cached(
                &lp.plan,
                &b_fin,
                &mut cache,
                &RenderOptions::default(),
                &NoMonitor,
            )
            .unwrap();
        let px = &image_of(&r.outputs[0].value).px;
        assert_eq!(
            (px.width(), px.height()),
            (400u32.div_ceil(1 << level), 300u32.div_ceil(1 << level))
        );
    }
}

/// E65-2：ダイヤモンド `blend(base, auto_levels(base), mask)`（`base = Input(0)` および `base = exposure(Input(0))`）で
/// 共有 `Downscale` 継ぎ目が高々 1 つだけ生成され、1 回目の解析後は `auto_levels` 引数・`blend.opacity` 変更で
/// 再解析も再縮小も走らないこと。また `blend1 -> auto_levels -> tone` では `blend1` が `full_set` に入り等倍評価されること。
#[test]
fn e65_diamond_auto_levels_shares_single_downscale_seam() {
    let engine = engine();
    let bg = photo_value(640, 480, PixelFormat::Rgb8, 23);
    let (shapes, fin, _) = make_inputs(&[(InputId(0), bg.clone(), 11)]);

    // (a) base = Input(0), mask = image.blank(Gray8) → Downscale は Input(0) の 1 個だけ！
    let build_diamond_input = |clip: f64, opacity: f64| {
        let mut g = Graph::new_single();
        let auto = push_node(
            &mut g,
            "adjust.auto_levels",
            1,
            json!({"clip": clip, "perChannel": true}),
            vec![PortRef::Input { id: InputId(0) }],
            1,
        );
        let mask = push_node(
            &mut g,
            "image.blank",
            1,
            json!({"width": 640, "height": 480, "format": "gray8", "color": [180, 180, 180, 255]}),
            vec![],
            2,
        );
        let blend = push_node(
            &mut g,
            "layer.blend",
            1,
            json!({"mode": "normal", "opacity": opacity, "offset": {"x": 0, "y": 0}}),
            vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: auto },
                PortRef::Node { id: mask },
            ],
            3,
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        g
    };
    let p1 = engine
        .compile(&build_diamond_input(1.0, 0.8), &shapes)
        .unwrap();
    let p2 = engine
        .compile(&build_diamond_input(2.5, 0.55), &shapes)
        .unwrap();
    let lp1 = engine.plan_level(&p1, 2).unwrap();
    let lp2 = engine.plan_level(&p2, 2).unwrap();
    assert_eq!((lp1.fallback, lp1.seam, lp1.plan.level()), (None, None, 2));
    assert_eq!(
        lp1.seams,
        vec![(PortRef::Input { id: InputId(0) }, SEAM_NODE)],
        "Input(0) は blend と auto_levels で 1 つの Downscale を共有すること"
    );
    assert_eq!(lp1.plan.seam_node_ids(), vec![SEAM_NODE]);

    let mut cache = NodeCache::new(1 << 30);
    let r1 = engine
        .render_cached(
            &lp1.plan,
            &fin,
            &mut cache,
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(r1.stats.analysis_solved, 1);

    let r2 = engine
        .render_cached(
            &lp2.plan,
            &fin,
            &mut cache,
            &RenderOptions {
                verify_hits: true,
                ..Default::default()
            },
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(
        (
            r2.stats.analysis_solved,
            r2.stats.analysis_hits,
            r2.stats.rescaled
        ),
        (0, 1, 0),
        "auto_levels と blend.opacity の変更で再解析も再縮小も走らないこと"
    );
    assert!(r2.stats.hits >= 2, "SEAM_NODE と mask がキャッシュヒット");

    // (b) base = exposure(Input(0)), mask = image.blank(Gray8) → exposure が full_set に入り共有 Downscale は 1 個だけ！
    let build_diamond_exp = |clip: f64, opacity: f64| {
        let mut g = Graph::new_single();
        let exp = push_node(
            &mut g,
            "adjust.exposure",
            1,
            json!({"ev": 0.4}),
            vec![PortRef::Input { id: InputId(0) }],
            1,
        );
        let auto = push_node(
            &mut g,
            "adjust.auto_levels",
            1,
            json!({"clip": clip, "perChannel": false}),
            vec![PortRef::Node { id: exp }],
            2,
        );
        let mask = push_node(
            &mut g,
            "image.blank",
            1,
            json!({"width": 640, "height": 480, "format": "gray8", "color": [128, 128, 128, 255]}),
            vec![],
            3,
        );
        let blend = push_node(
            &mut g,
            "layer.blend",
            1,
            json!({"mode": "normal", "opacity": opacity, "offset": {"x": 0, "y": 0}}),
            vec![
                PortRef::Node { id: exp },
                PortRef::Node { id: auto },
                PortRef::Node { id: mask },
            ],
            4,
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        (g, exp, auto, blend)
    };
    let (ge1, exp_id, _, _) = build_diamond_exp(1.0, 0.9);
    let (ge2, _, _, _) = build_diamond_exp(3.0, 0.4);
    let pe1 = engine.compile(&ge1, &shapes).unwrap();
    let pe2 = engine.compile(&ge2, &shapes).unwrap();
    let lpe1 = engine.plan_level(&pe1, 2).unwrap();
    let lpe2 = engine.plan_level(&pe2, 2).unwrap();
    assert_eq!(
        (lpe1.fallback, lpe1.seam, lpe1.plan.level()),
        (None, Some(exp_id), 2)
    );
    assert_eq!(
        lpe1.seams,
        vec![(PortRef::Node { id: exp_id }, SEAM_NODE)],
        "exp を blend と auto_levels が 1 つの Downscale で共有すること"
    );
    assert!(lpe1.plan.shares_node(&pe1, exp_id));
    let mut cache2 = NodeCache::new(1 << 30);
    let re1 = engine
        .render_cached(
            &lpe1.plan,
            &fin,
            &mut cache2,
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(re1.stats.analysis_solved, 1);
    let re2 = engine
        .render_cached(
            &lpe2.plan,
            &fin,
            &mut cache2,
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(
        (
            re2.stats.analysis_solved,
            re2.stats.analysis_hits,
            re2.stats.rescaled
        ),
        (0, 1, 0)
    );
    assert_eq!(
        re2.stats.misses, 2,
        "auto_levels と blend だけ再計算（exp は再計算しない）"
    );

    // (c) blend1(Input(0), Input(1)) -> auto_levels -> tone：blend1 が full_set に入り共有継ぎ目になる
    let overlay = photo_value(200, 160, PixelFormat::Rgba8, 41);
    let mut gc = Graph::new_single();
    let in1 = add_fixed_input(&mut gc, 1);
    let blend1 = push_node(
        &mut gc,
        "layer.blend",
        1,
        json!({"mode": "normal", "opacity": 0.6, "offset": {"x": 20, "y": 10}}),
        vec![
            PortRef::Input { id: InputId(0) },
            PortRef::Input { id: in1 },
        ],
        1,
    );
    let auto = push_node(
        &mut gc,
        "adjust.auto_levels",
        1,
        json!({"clip": 1.0, "perChannel": false}),
        vec![PortRef::Node { id: blend1 }],
        2,
    );
    let tone = push_node(
        &mut gc,
        "adjust.tone",
        1,
        json!({"contrast": 12.0}),
        vec![PortRef::Node { id: auto }],
        3,
    );
    gc.outputs[0].from = PortRef::Node { id: tone };
    let (c_shapes, c_fin, _) = make_inputs(&[(InputId(0), bg, 11), (in1, overlay, 12)]);
    let pc = engine.compile(&gc, &c_shapes).unwrap();
    let lpc = engine.plan_level(&pc, 2).unwrap();
    assert_eq!(
        (lpc.fallback, lpc.seam, lpc.plan.level()),
        (None, Some(blend1), 2)
    );
    assert!(lpc.plan.shares_node(&pc, blend1));
    assert_eq!(lpc.seams, vec![(PortRef::Node { id: blend1 }, SEAM_NODE)]);
    let mut cache3 = NodeCache::new(1 << 30);
    let rc1 = engine
        .render_cached(
            &lpc.plan,
            &c_fin,
            &mut cache3,
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(rc1.stats.analysis_solved, 1);
}

/// E65-3：複数継ぎ目の独立性。メインチェーンの `paint.actions`（継ぎ目 0）と上のブランチの `paint.actions`（継ぎ目 1）を持つ文書で、
/// 上のブランチに 2 本目のブラシを足したときメインチェーンの継ぎ目はキャッシュヒット（再縮小しない）のまま、
/// 上のブランチの継ぎ目だけが差分再縮小（`rescaled == 1`）・差分追記（`appended == 1`）し、まっさらな描画とビット一致する。
#[test]
fn e65_multi_seam_branch_edit_preserves_spine_seam_cache() {
    let engine = engine();
    let bg = photo_value(800, 600, PixelFormat::Rgb8, 5);
    let (shapes, fin, _) = make_inputs(&[(InputId(0), bg, 21)]);

    let build = |branch_strokes: &[PaintAction]| {
        let mut g = Graph::new_single();
        let spine_paint = push_node(
            &mut g,
            "paint.actions",
            1,
            json!({"actions": [stroke(&[(20, 20), (80, 60)], 6, [10, 220, 30, 255])]}),
            vec![PortRef::Input { id: InputId(0) }],
            1,
        );
        let blank = push_node(
            &mut g,
            "image.blank",
            1,
            json!({"width": 800, "height": 600, "format": "rgba8", "color": [0, 0, 0, 0]}),
            vec![],
            2,
        );
        let branch_paint = push_node(
            &mut g,
            "paint.actions",
            1,
            json!({"actions": branch_strokes}),
            vec![PortRef::Node { id: blank }],
            3,
        );
        let blend = push_node(
            &mut g,
            "layer.blend",
            1,
            json!({"mode": "normal", "opacity": 0.9, "offset": {"x": 0, "y": 0}}),
            vec![
                PortRef::Node { id: spine_paint },
                PortRef::Node { id: branch_paint },
            ],
            4,
        );
        let tone = push_node(
            &mut g,
            "adjust.tone",
            1,
            json!({"contrast": 8.0}),
            vec![PortRef::Node { id: blend }],
            5,
        );
        g.outputs[0].from = PortRef::Node { id: tone };
        (g, spine_paint, branch_paint)
    };

    let s1 = stroke(&[(30, 30), (60, 50)], 5, [250, 20, 20, 255]);
    let s2 = stroke(&[(600, 420), (640, 460)], 5, [20, 40, 250, 255]);

    let (g1, spine_id, branch_id) = build(std::slice::from_ref(&s1));
    let (g2, _, _) = build(&[s1, s2]);
    let p1 = engine.compile(&g1, &shapes).unwrap();
    let p2 = engine.compile(&g2, &shapes).unwrap();
    let lp1 = engine.plan_level(&p1, 2).unwrap();
    let lp2 = engine.plan_level(&p2, 2).unwrap();

    assert_eq!(lp1.fallback, None);
    assert_eq!(lp1.seam, None, "複数継ぎ目のとき単一補助 seam は None");
    assert_eq!(lp1.seams.len(), 2);
    assert_eq!(lp1.seams[0], (PortRef::Node { id: spine_id }, SEAM_NODE));
    assert_eq!(
        lp1.seams[1],
        (PortRef::Node { id: branch_id }, NodeId(SEAM_NODE.0 - 1))
    );
    assert_eq!(
        lp1.plan.seam_node_ids(),
        vec![SEAM_NODE, NodeId(SEAM_NODE.0 - 1)]
    );

    let mut cache = NodeCache::new(1 << 30);
    let r1 = engine
        .render_cached(
            &lp1.plan,
            &fin,
            &mut cache,
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(r1.stats.rescaled, 0);

    // 2 本目のブラシを上のブランチへ追加：メインチェーンの継ぎ目はヒットし、上のブランチだけ差分追記＋差分再縮小！
    let r2 = engine
        .render_cached(
            &lp2.plan,
            &fin,
            &mut cache,
            &RenderOptions {
                verify_hits: true,
                ..Default::default()
            },
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(
        r2.stats.appended, 1,
        "上のブランチ paint.actions のみ差分追記"
    );
    assert_eq!(r2.stats.rescaled, 1, "上のブランチの継ぎ目だけ差分再縮小");
    assert!(
        r2.stats.hits >= 2,
        "メインチェーンの paint と継ぎ目はキャッシュヒット"
    );

    let mut fresh_cache = NodeCache::new(1 << 30);
    let fresh = engine
        .render_cached(
            &lp2.plan,
            &fin,
            &mut fresh_cache,
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(
        r2.outputs[0].value.digest().unwrap(),
        fresh.outputs[0].value.digest().unwrap()
    );
}

/// E65-4：ブランチ別の `Indexed8` 処理。大きな `Rgb8` 写真のメインチェーンの上に `Indexed8` スタンプブランチ
/// （そのまま合成・`palette.replace` 経由の合成）が乗っても文書全体は `LevelFallback::Indexed` に落ちず
/// レベル 2 で計画・描画できること。一方、最終出力が `Indexed8` の経路は従来どおり `LevelFallback::Indexed` に落ちること。
#[test]
fn e65_indexed8_stamp_branch_does_not_fallback_rgb8_spine() {
    let engine = engine();
    let bg = photo_value(2000, 1500, PixelFormat::Rgb8, 33);
    let stamp = indexed_sticker(64, 64);

    // (a) Rgb8 メインチェーン + Indexed8 固定スタンプ直接合成 → レベル 2 でフォールバックなし
    let mut ga = Graph::new_single();
    let in1 = add_fixed_input(&mut ga, 1);
    let exp = push_node(
        &mut ga,
        "adjust.exposure",
        1,
        json!({"ev": 0.25}),
        vec![PortRef::Input { id: InputId(0) }],
        1,
    );
    let blend = push_node(
        &mut ga,
        "layer.blend",
        1,
        json!({"mode": "normal", "opacity": 1.0, "offset": {"x": 120, "y": 80}}),
        vec![PortRef::Node { id: exp }, PortRef::Input { id: in1 }],
        2,
    );
    ga.outputs[0].from = PortRef::Node { id: blend };

    let (shapes, fin, _) = make_inputs(&[(InputId(0), bg.clone(), 31), (in1, stamp.clone(), 32)]);
    let pa = engine.compile(&ga, &shapes).unwrap();
    let lpa = engine.plan_level(&pa, 2).unwrap();
    assert_eq!(
        lpa.fallback, None,
        "Indexed8 スタンプブランチでメインチェーンがレベル 0 へ落ちない"
    );
    assert_eq!(lpa.plan.level(), 2);
    assert_eq!(lpa.seams.len(), 2);
    let mut cache = NodeCache::new(1 << 30);
    let ra = engine
        .render_cached(
            &lpa.plan,
            &fin,
            &mut cache,
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(
        (
            image_of(&ra.outputs[0].value).px.width(),
            image_of(&ra.outputs[0].value).px.height()
        ),
        (500, 375)
    );
    let ar = engine
        .render_area(
            &lpa.plan,
            &fin,
            &mut NodeCache::new(1 << 30),
            &AreaRequest {
                output: OutputId(0),
                area: Area::rect(0, IRect::new(20, 15, 60, 40)),
            },
            None,
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(ar.stats.fallbacks, 0);

    // (b) Rgb8 メインチェーン + Indexed8 スタンプ -> palette.replace -> layer.blend →
    //     palette.replace は等倍で動き、境界の Downscale で Rgba8 化してメインチェーンはレベル 2 のまま！
    let build_pal_branch = |color1: [u8; 4]| {
        let mut g = Graph::new_single();
        let in1 = add_fixed_input(&mut g, 1);
        let exp = push_node(
            &mut g,
            "adjust.exposure",
            1,
            json!({"ev": 0.25}),
            vec![PortRef::Input { id: InputId(0) }],
            1,
        );
        let rep = push_node(
            &mut g,
            "palette.replace",
            1,
            json!({"entries": [{"index": 1, "color": color1}]}),
            vec![PortRef::Input { id: in1 }],
            2,
        );
        let blend = push_node(
            &mut g,
            "layer.blend",
            1,
            json!({"mode": "normal", "opacity": 1.0, "offset": {"x": 120, "y": 80}}),
            vec![PortRef::Node { id: exp }, PortRef::Node { id: rep }],
            3,
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        (g, exp, rep)
    };
    let (gb1, exp_b, rep_b) = build_pal_branch([255, 255, 0, 255]);
    let (gb2, _, _) = build_pal_branch([0, 255, 255, 255]);
    let pb1 = engine.compile(&gb1, &shapes).unwrap();
    let pb2 = engine.compile(&gb2, &shapes).unwrap();
    let lpb1 = engine.plan_level(&pb1, 2).unwrap();
    let lpb2 = engine.plan_level(&pb2, 2).unwrap();
    assert_eq!(lpb1.fallback, None);
    assert_eq!(lpb1.plan.level(), 2);
    assert!(
        lpb1.plan.shares_node(&pb1, rep_b),
        "palette.replace は等倍（full_set）のまま共有される"
    );
    assert!(
        !lpb1.plan.shares_node(&pb1, exp_b),
        "メインチェーンの exposure はレベル 2 で縮小実行される"
    );
    let rb1 = engine
        .render_cached(
            &lpb1.plan,
            &fin,
            &mut NodeCache::new(1 << 30),
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap();
    let rb2 = engine
        .render_cached(
            &lpb2.plan,
            &fin,
            &mut NodeCache::new(1 << 30),
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap();
    assert_ne!(
        rb1.outputs[0].value.digest().unwrap(),
        rb2.outputs[0].value.digest().unwrap(),
        "パレット置換の結果がレベル 2 の合成に反映される"
    );

    // (c) 最終出力が Indexed8 の経路は従来どおり LevelFallback::Indexed でレベル 0 に落ちる
    let mut gc = Graph::new_single();
    let flip = push_node(
        &mut gc,
        "image.flip",
        1,
        json!({"axis": "horizontal"}),
        vec![PortRef::Input { id: InputId(0) }],
        1,
    );
    gc.outputs[0].from = PortRef::Node { id: flip };
    let (idx_shapes, _, _) = make_inputs(&[(InputId(0), stamp, 33)]);
    let pc = engine.compile(&gc, &idx_shapes).unwrap();
    let lpc = engine.plan_level(&pc, 2).unwrap();
    assert_eq!(lpc.fallback, Some(LevelFallback::Indexed(flip)));
    assert_eq!(lpc.plan.level(), 0);
}

/// E65-5：ユーザーノード ID 予約帯（`MAX_USER_NODE_ID`）による合成継ぎ目 ID の非衝突保護。
/// 予約帯以上の `node.id` / `next_id` を持つ外部 JSON は `doc::load`・`check_structure`・`compile`・
/// `EditSession::open` で拒否され、`push_linear`・`compose`・`Edit::AddNode` も予約帯へ踏み込まない。
/// 上限ちょうど（`node.id == MAX_USER_NODE_ID - 1`, `next_id == MAX_USER_NODE_ID`）の文書は通り、
/// `plan_level` で合成継ぎ目と衝突しない。
#[test]
fn e65_user_node_id_reserved_band_prevents_seam_collision() {
    let engine = engine();
    let bg = photo_value(128, 96, PixelFormat::Rgb8, 7);
    let (shapes, fin, _) = make_inputs(&[(InputId(0), bg, 41)]);

    // 1. next_id が予約帯（MAX_USER_NODE_ID + 1 や u32::MAX）の外部 JSON は拒否
    for bad_next in [MAX_USER_NODE_ID + 1, u32::MAX] {
        let mut g = Graph::new_single();
        g.next_id = bad_next;
        assert!(g.check_structure(100).has_errors(), "next_id={bad_next}");
        assert!(engine.compile(&g, &shapes).is_err());
        assert!(
            EditSession::open(&engine, &g, Digest::default(), HistoryLimits::default()).is_err()
        );
        let raw = serde_json::to_vec(&g).unwrap();
        assert!(
            doc::load(&raw).is_err(),
            "doc::load must reject next_id={bad_next}"
        );
    }

    // 2. node.id == MAX_USER_NODE_ID の外部 JSON も拒否
    let mut bad_node = Graph::new_single();
    bad_node.next_id = MAX_USER_NODE_ID + 1;
    bad_node.nodes.push(Node {
        id: NodeId(MAX_USER_NODE_ID),
        op: "image.flip".into(),
        v: 1,
        params: json!({"axis": "horizontal"}),
        inputs: vec![PortRef::Input { id: InputId(0) }],
        seed: 0,
        enabled: true,
        meta: None,
    });
    bad_node.outputs[0].from = PortRef::Node {
        id: NodeId(MAX_USER_NODE_ID),
    };
    assert!(bad_node.check_structure(100).has_errors());
    assert!(doc::load(&serde_json::to_vec(&bad_node).unwrap()).is_err());

    // 3. push_linear / compose / Edit::AddNode が予約帯に踏み込まない
    let mut g_push = Graph::new_single();
    g_push.next_id = MAX_USER_NODE_ID;
    assert!(
        g_push
            .push_linear("image.flip", 1, json!({"axis": "horizontal"}), 0)
            .is_err()
    );

    let mut base = Graph::new_single();
    base.next_id = MAX_USER_NODE_ID;
    let mut recipe = Graph::new_single();
    recipe
        .push_linear("image.flip", 1, json!({"axis": "horizontal"}), 0)
        .unwrap();
    assert!(doc::compose(&base, &recipe).is_err());

    let mut sess =
        EditSession::open(&engine, &base, Digest::default(), HistoryLimits::default()).unwrap();
    assert!(
        sess.commit(
            &engine,
            Edit::AddNode {
                at: 0,
                op: "image.flip".into(),
                v: 1,
                params: json!({"axis": "horizontal"}),
                seed: None,
                extra_inputs: vec![],
            },
            CommitMode::Step,
        )
        .is_err()
    );

    // 4. 上限ちょうど（node.id = MAX_USER_NODE_ID - 1, next_id = MAX_USER_NODE_ID）は通り継ぎ目と衝突しない
    let mut edge = Graph::new_single();
    let max_user = NodeId(MAX_USER_NODE_ID - 1);
    edge.next_id = MAX_USER_NODE_ID;
    edge.nodes.push(Node {
        id: max_user,
        op: "paint.actions".into(),
        v: 1,
        params: json!({"actions": []}),
        inputs: vec![PortRef::Input { id: InputId(0) }],
        seed: 0,
        enabled: true,
        meta: None,
    });
    edge.outputs[0].from = PortRef::Node { id: max_user };
    let loaded = doc::load(&edge.to_canonical_json().unwrap()).unwrap();
    let plan = engine.compile(&loaded, &shapes).unwrap();
    let lp = engine.plan_level(&plan, 2).unwrap();
    assert_eq!(
        (lp.fallback, lp.seam, lp.plan.level()),
        (None, Some(max_user), 2)
    );
    assert_ne!(lp.seams[0].1, max_user);
    assert_eq!(lp.seams[0].1, SEAM_NODE);
    let mut cache = NodeCache::new(1 << 30);
    let _ = engine
        .render_cached(
            &lp.plan,
            &fin,
            &mut cache,
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap();
}

/// E65-6：ランダムな分岐 DAG（`testing::region::random_dag`）60 件で `check_levels`（レベル 1〜3 の
/// 計画・共有指紋・冷えたキャッシュ＝温まったキャッシュ `verify_hits`・`render_area` 一致）と
/// 1/16 スレッド決定性がすべて通ること。
#[test]
fn e65_random_dags_plan_levels_sound_and_deterministic() {
    let engine = engine();
    let mut r = determinism::rng(202_603);
    let mut counts = LevelCounts::default();
    let fmts = [
        PixelFormat::Rgba8,
        PixelFormat::Rgb8,
        PixelFormat::Gray8,
        PixelFormat::Rgba16,
    ];
    for case in 0..60u64 {
        let w = 64 + below(&mut r, 240) as u32;
        let h = 48 + below(&mut r, 180) as u32;
        let fmt = fmts[below(&mut r, fmts.len() as u64) as usize];
        let v = InputGen::Noise {
            w,
            h,
            fmt,
            seed: case + 500,
        }
        .generate()
        .unwrap();
        let branches = 1 + below(&mut r, 3) as usize;
        let g = random_dag(&engine, &mut r, &v.shape(), branches, case % 3 == 0);
        let (shapes, fin, plain) = make_inputs(&[(InputId(0), v, (case & 0xff) as u8)]);
        let Ok(plan) = engine.compile(&g, &shapes) else {
            continue;
        };
        let full_ok = engine.render(&plan, &plain, &NoMonitor).is_ok();
        let one = pool(3)
            .install(|| check_levels(&engine, &plan, &fin, full_ok, case + 700))
            .unwrap_or_else(|e| panic!("case={case}：{e}（{g:?}）"));
        for level in 1..=MAX_LEVEL {
            let lp = engine.plan_level(&plan, level).unwrap();
            if lp.fallback.is_some() || !full_ok {
                continue;
            }
            let a = pool(1).install(|| {
                engine
                    .render_cached(
                        &lp.plan,
                        &fin,
                        &mut NodeCache::new(1 << 30),
                        &RenderOptions::default(),
                        &NoMonitor,
                    )
                    .unwrap()
                    .outputs[0]
                    .value
                    .digest()
                    .unwrap()
            });
            let b = pool(16).install(|| {
                engine
                    .render_cached(
                        &lp.plan,
                        &fin,
                        &mut NodeCache::new(1 << 30),
                        &RenderOptions::default(),
                        &NoMonitor,
                    )
                    .unwrap()
                    .outputs[0]
                    .value
                    .digest()
                    .unwrap()
            });
            assert_eq!(a, b, "case={case} level={level}");
        }
        counts.add(&one);
    }
    eprintln!("e65_random_dags_plan_levels：{counts:?}");
    assert!(counts.drawn >= 120, "{counts:?}");
    assert_eq!(counts.failed, 0, "{counts:?}");
}
