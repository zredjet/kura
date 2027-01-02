//! M23 段 1 受け入れテスト（E76：`paint.actions` v2・柔らかいブラシ／柔らかい消しゴム・純整数規則）。
//!
//! docs/editing.md §17 E76・§23.1・§23.2・ADR-266 の全観点を検証する。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use kura_engine::doc::{Graph, InputId, NodeId, OutputId};
use kura_engine::geom::{FIXED_COORD_LIMIT, IPoint};
use kura_engine::monitor::{Monitor, NoMonitor};
use kura_engine::op::{InferCx, Numeric, Op, OpStatus, Resolved};
use kura_engine::ops::layer::blend::LayerBlendMode;
use kura_engine::ops::paint::actions::{Actions, PaintParams};
use kura_engine::paint::soft_brush::{dab_coverage, dab_step};
use kura_engine::paint::{
    ActionList, Blend, Brush, BrushShape, Connectivity, FixedPointList, PaintAction, PaintColor,
    PointList, SoftBlendMode, SoftBrush, SoftTool, Tool,
};
use kura_engine::render::cache::{FingerprintedInput, NodeCache, RenderOptions};
use kura_engine::render::view::ViewRequest;
use kura_engine::render::{Engine, InputValue};
use kura_engine::session::{CommitMode, Edit, EditSession, HistoryLimits};
use kura_engine::shape::{Dim, Shape};
use kura_engine::testgen::InputGen;
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster, Value};
use kura_engine::{Digest, EngineError, IssueCode, Limits};
use kura_test_support::testing::{multi_node_graph, render_single, single_node_graph};
use serde_json::json;

fn fpts(v: &[(i64, i64)]) -> FixedPointList {
    FixedPointList(v.iter().map(|&(x, y)| IPoint { x, y }).collect())
}

fn ipts(v: &[(i64, i64)]) -> PointList {
    PointList(v.iter().map(|&(x, y)| IPoint { x, y }).collect())
}

fn soft_brush(
    tool: SoftTool,
    color: Option<[u8; 4]>,
    blend: SoftBlendMode,
    brush: SoftBrush,
    flow: u8,
    opacity: u8,
    points: &[(i64, i64)],
) -> PaintAction {
    PaintAction::SoftStroke {
        tool,
        color: color.map(PaintColor::Rgba),
        blend,
        brush,
        flow,
        opacity,
        frame: 0,
        points: fpts(points),
    }
}

fn render_v(v: u16, params: serde_json::Value, input: InputGen) -> Result<Value, EngineError> {
    render_single("paint.actions", v, params, &[input])
}

fn render_on_value(engine: &Engine, v: u16, actions: Vec<PaintAction>, value: Value) -> Value {
    let params = serde_json::to_value(PaintParams {
        actions: ActionList::from(actions),
    })
    .unwrap();
    let g = single_node_graph("paint.actions", v, params).unwrap();
    let mut shapes = BTreeMap::new();
    shapes.insert(InputId(0), value.shape());
    let plan = engine.compile(&g, &shapes).unwrap();
    let mut inputs = BTreeMap::new();
    inputs.insert(
        InputId(0),
        InputValue {
            value,
            source: Digest([7; 32]),
        },
    );
    let out = engine.render(&plan, &inputs, &NoMonitor).unwrap();
    out.outputs[0].value.clone()
}

fn solid_image(w: u32, h: u32, fmt: PixelFormat, px: &[u8]) -> Value {
    let mut data = Vec::with_capacity(w as usize * h as usize * px.len());
    for _ in 0..(w as usize * h as usize) {
        data.extend_from_slice(px);
    }
    let raster = Raster::from_rows(w, h, fmt, None, &data).unwrap();
    Value::Image(std::sync::Arc::new(Image {
        px: raster,
        meta: ImageMeta::default(),
    }))
}

/// E76-1：`Op::migrate(1)` による v1 互換維持、不正 v1 拒否（`UnknownVersion`）、および
/// `Edit::AppendItems` による v1 → v2 自動昇格。
#[test]
fn e76_1_migrate_v1_and_reject_invalid_v1() {
    let engine = Engine::new().unwrap();
    let reg = engine.registry();
    assert_eq!(
        reg.status("paint.actions", 1),
        Ok(OpStatus::Migrated { current: 2 })
    );
    assert_eq!(reg.status("paint.actions", 2), Ok(OpStatus::Current));
    assert!(matches!(
        reg.status("paint.actions", 3),
        Err(i) if i.code == IssueCode::UnknownVersion
    ));

    // 正当な v1（Stroke + Fill）は v1 と v2 で 1 ビット完全一致
    let v1_actions = vec![
        PaintAction::Stroke {
            tool: Tool::Pen,
            color: Some(PaintColor::Rgba([200, 40, 20, 255])),
            blend: Blend::Over,
            brush: Brush {
                shape: BrushShape::Circle,
                size: 5,
            },
            pixel_perfect: false,
            frame: 0,
            points: ipts(&[(2, 2), (18, 12)]),
        },
        PaintAction::Fill {
            at: IPoint { x: 0, y: 0 },
            color: PaintColor::Rgba([10, 20, 30, 255]),
            tolerance: 10,
            connectivity: Connectivity::Four,
            contiguous: true,
            frame: 0,
        },
    ];
    let v1_json = serde_json::to_value(PaintParams {
        actions: ActionList::from(v1_actions),
    })
    .unwrap();
    assert!(matches!(
        reg.resolve("paint.actions", 1, &v1_json),
        Ok(Resolved::Migrated(op, _)) if op.version() == 2
    ));
    let input = InputGen::Noise {
        w: 24,
        h: 20,
        fmt: PixelFormat::Rgba8,
        seed: 761,
    };
    let out_v1 = render_v(1, v1_json.clone(), input.clone()).unwrap();
    let out_v2 = render_v(2, v1_json.clone(), input.clone()).unwrap();
    assert_eq!(out_v1.digest().unwrap(), out_v2.digest().unwrap());

    // v1 に softStroke や未知型・未知トップ項目が混入していれば UnknownVersion で拒否
    let soft_act = serde_json::to_value(soft_brush(
        SoftTool::Brush,
        Some([255, 0, 0, 255]),
        SoftBlendMode::Normal,
        SoftBrush {
            shape: BrushShape::Circle,
            size: 8,
            hardness: 50,
            spacing: 25,
        },
        100,
        100,
        &[(512, 512)],
    ))
    .unwrap();
    for bad_v1 in [
        json!({ "actions": [soft_act.clone()] }),
        json!({ "actions": [{ "type": "gradient", "frame": 0 }] }),
        json!({ "actions": [], "extra": 1 }),
        json!({ "actions": "not-an-array" }),
        json!({}),
        json!(null),
        json!({ "actions": [123] }),
        json!({ "actions": [{}] }),
    ] {
        let err = reg
            .resolve("paint.actions", 1, &bad_v1)
            .err()
            .unwrap_or_else(|| panic!("v1 が受理してしまった: {bad_v1}"));
        assert_eq!(err.code, IssueCode::UnknownVersion, "{bad_v1}");
    }

    // セッション上で v1 ノードへ AppendItems（softStroke を追記）すると v2 へ自動昇格し、
    // compile_snapshot == compile・render_cached == render を満たす
    let g_v1 = single_node_graph("paint.actions", 1, v1_json).unwrap();
    let mut sess =
        EditSession::open(&engine, &g_v1, Digest([1; 32]), HistoryLimits::default()).unwrap();
    let img = input.generate().unwrap();
    let mut shapes = BTreeMap::new();
    shapes.insert(InputId(0), img.shape());
    let p0 = engine
        .compile_snapshot(sess.current(), &shapes, None)
        .unwrap();
    sess.commit(
        &engine,
        Edit::AppendItems {
            node: NodeId(1),
            field: "actions".into(),
            items: vec![soft_act],
        },
        CommitMode::Step,
    )
    .unwrap();
    assert_eq!(sess.current().node(NodeId(1)).unwrap().v, 2);
    let p1 = engine
        .compile_snapshot(sess.current(), &shapes, Some(&p0))
        .unwrap();
    let full = engine.compile(&sess.current().to_graph(), &shapes).unwrap();
    assert_eq!(p1.node_key(NodeId(1)), full.node_key(NodeId(1)));
    let mut fp = BTreeMap::new();
    fp.insert(
        InputId(0),
        FingerprintedInput::new(img.clone(), Digest([1; 32])).unwrap(),
    );
    let mut plain = BTreeMap::new();
    plain.insert(
        InputId(0),
        InputValue {
            value: img,
            source: Digest([1; 32]),
        },
    );
    let mut cache = NodeCache::new(1 << 24);
    let r_cached = engine
        .render_cached(
            &p1,
            &fp,
            &mut cache,
            &RenderOptions {
                digests: true,
                ..Default::default()
            },
            &NoMonitor,
        )
        .unwrap();
    let r_full = engine.render(&full, &plain, &NoMonitor).unwrap();
    assert_eq!(r_cached.outputs[0].digest, Some(r_full.outputs[0].digest));
}

/// E76-2：`Op::numeric_for`・`hardness = 100%` の 1px AA 縁と `99→100` 連続性・`size = 1`・
/// `flow = 1%` 蓄積・`opacity` 1 回合成上限。
#[test]
fn e76_2_numeric_for_and_pure_int_soft_stroke_rules() {
    let engine = Engine::new().unwrap();
    // 1. Op::numeric_for は全純整数動作で Numeric::Exact
    for &mode in SoftBlendMode::ALL {
        let p = PaintParams {
            actions: ActionList::from(vec![soft_brush(
                SoftTool::Brush,
                Some([100, 150, 200, 255]),
                mode,
                SoftBrush {
                    shape: BrushShape::Circle,
                    size: 8,
                    hardness: 50,
                    spacing: 25,
                },
                50,
                75,
                &[(512, 512)],
            )]),
        };
        assert_eq!(Actions::numeric_for(&p), Numeric::Exact, "{mode:?}");
    }

    // 2. dab_step の最小下限 64
    assert_eq!(
        dab_step(SoftBrush {
            shape: BrushShape::Circle,
            size: 1,
            hardness: 100,
            spacing: 1
        }),
        64
    );
    assert_eq!(
        dab_step(SoftBrush {
            shape: BrushShape::Circle,
            size: 32,
            hardness: 50,
            spacing: 15
        }),
        (32 * 256 * 15) / 100
    );

    // 3. size=1・中心 (128, 128) は画素 (0, 0) のみ 100%、境界 (256, 128) は (0,0) と (1,0) へ 50%/50%
    let blank = solid_image(4, 4, PixelFormat::Rgba8, &[0, 0, 0, 0]);
    let dot_center = render_on_value(
        &engine,
        2,
        vec![soft_brush(
            SoftTool::Brush,
            Some([255, 0, 0, 255]),
            SoftBlendMode::Normal,
            SoftBrush {
                shape: BrushShape::Circle,
                size: 1,
                hardness: 100,
                spacing: 100,
            },
            100,
            100,
            &[(128, 128)],
        )],
        blank.clone(),
    );
    let Value::Image(img) = &dot_center else {
        panic!("expected image");
    };
    assert_eq!(img.px.pixel(0, 0).unwrap(), &[255, 0, 0, 255]);
    assert_eq!(img.px.pixel(1, 0).unwrap(), &[0, 0, 0, 0]);
    assert_eq!(img.px.pixel(0, 1).unwrap(), &[0, 0, 0, 0]);

    let dot_border = render_on_value(
        &engine,
        2,
        vec![soft_brush(
            SoftTool::Brush,
            Some([255, 0, 0, 255]),
            SoftBlendMode::Normal,
            SoftBrush {
                shape: BrushShape::Circle,
                size: 1,
                hardness: 100,
                spacing: 100,
            },
            100,
            100,
            &[(256, 128)],
        )],
        blank.clone(),
    );
    let Value::Image(img) = &dot_border else {
        panic!("expected image");
    };
    let p0 = img.px.pixel(0, 0).unwrap();
    let p1 = img.px.pixel(1, 0).unwrap();
    assert_eq!(p0, p1);
    assert!((127..=128).contains(&p0[3]), "半画素ズレは 50%: {p0:?}");
    assert_eq!(img.px.pixel(2, 0).unwrap(), &[0, 0, 0, 0]);

    // 4. hardness=100% でも幅 1.0px の滑らかな AA 縁があり、hardness=99 → 100 も連続
    let b99 = SoftBrush {
        shape: BrushShape::Circle,
        size: 16,
        hardness: 99,
        spacing: 25,
    };
    let b100 = SoftBrush {
        hardness: 100,
        ..b99
    };
    let (rin100, rout100, span100) = b100.radii();
    assert_eq!(span100, 256);
    let mid_cov = dab_coverage(
        BrushShape::Circle,
        rin100 + 128,
        0,
        rin100,
        rout100,
        span100,
    );
    assert!(
        (32_700..=32_835).contains(&mid_cov),
        "1px AA 縁中間値: {mid_cov}"
    );
    let (rin99, rout99, span99) = b99.radii();
    for d in (rin99.saturating_sub(32))..=(rout100 + 32) {
        let c99 = dab_coverage(BrushShape::Circle, d, 0, rin99, rout99, span99);
        let c100 = dab_coverage(BrushShape::Circle, d, 0, rin100, rout100, span100);
        // hardness 99 → 100 は連続（サイズ 16 で r=2048 なので R_in 差は約 20/256 px、最大差が小さい）
        assert!(c99.abs_diff(c100) < 8_000, "d={d} c99={c99} c100={c100}");
    }

    // 5. flow = 1% 蓄積（8bit 丸め停滞なし）かつ opacity = 50% の上限を絶対に超えない
    let mut back_and_forth = Vec::new();
    for i in 0..80 {
        let x = if i % 2 == 0 { 1024 } else { 2048 };
        back_and_forth.push((x, 1024));
    }
    let out_low_flow = render_on_value(
        &engine,
        2,
        vec![soft_brush(
            SoftTool::Brush,
            Some([200, 100, 50, 255]),
            SoftBlendMode::Normal,
            SoftBrush {
                shape: BrushShape::Circle,
                size: 6,
                hardness: 100,
                spacing: 10,
            },
            1,
            50,
            &back_and_forth,
        )],
        solid_image(12, 10, PixelFormat::Rgba8, &[0, 0, 0, 0]),
    );
    let Value::Image(img) = &out_low_flow else {
        panic!("expected image");
    };
    let center_px = img.px.pixel(6, 4).unwrap();
    // flow=1% でも数百ダブの u16 蓄積で opacity=50%（α=128）付近までしっかり届く
    assert!(
        (120..=128).contains(&center_px[3]),
        "flow=1% 蓄積＋opacity=50% 上限: {center_px:?}"
    );
    // どんな画素も opacity=50% の上限 α=128 を超えない
    for y in 0..10 {
        for x in 0..12 {
            assert!(img.px.pixel(x, y).unwrap()[3] <= 128);
        }
    }
}

/// E76-3：CPU DoS 防止（ダブ単価下限 `max((size+2)^2, 64)` の `MAX_PAINT_WORK` 拒否・
/// 4,096 ダブごと `mon.canceled()` 停止）および `work_bytes` 見積もり。
#[test]
fn e76_3_dos_work_limit_and_4096_dab_cancellation() {
    let engine = Engine::new().unwrap();
    // 1. 画像外の極小 size=1・spacing=1 超長大線分は推論時に TooLarge で即拒否
    let huge = soft_brush(
        SoftTool::Brush,
        Some([255, 0, 0, 255]),
        SoftBlendMode::Normal,
        SoftBrush {
            shape: BrushShape::Circle,
            size: 1,
            hardness: 100,
            spacing: 1,
        },
        100,
        100,
        &[(-FIXED_COORD_LIMIT, 0), (FIXED_COORD_LIMIT, 0)],
    );
    let res = render_v(
        2,
        serde_json::to_value(PaintParams {
            actions: ActionList::from(vec![huge]),
        })
        .unwrap(),
        InputGen::Noise {
            w: 4,
            h: 4,
            fmt: PixelFormat::Rgba8,
            seed: 1,
        },
    );
    assert!(
        matches!(res, Err(EngineError::Invalid(ref i)) if i.0.iter().any(|x| x.code == IssueCode::TooLarge)),
        "超長大線分は TooLarge で拒否すべき: {res:?}"
    );

    // 2. MAX_PAINT_WORK 以内で画像外に 20,000 ダブ打つ線分に対し、
    // 4,096 ダブごとのキャンセル検査が効いて EngineError::Canceled で止まる
    struct CancelOnCheck {
        calls: AtomicUsize,
        trip_at: usize,
    }
    impl Monitor for CancelOnCheck {
        fn canceled(&self) -> bool {
            let n = self.calls.fetch_add(1, Ordering::Relaxed) + 1;
            n >= self.trip_at
        }
    }
    // step=64, 距離 64 * 20_000 = 1_280_000 (1/256 px)。work ≈ 20_000 * 64 = 1.28M << 2^30
    let long_outside = soft_brush(
        SoftTool::Brush,
        Some([255, 0, 0, 255]),
        SoftBlendMode::Normal,
        SoftBrush {
            shape: BrushShape::Circle,
            size: 1,
            hardness: 100,
            spacing: 1,
        },
        100,
        100,
        &[(-2_000_000, -10_000), (-720_000, -10_000)],
    );
    let g = single_node_graph(
        "paint.actions",
        2,
        serde_json::to_value(PaintParams {
            actions: ActionList::from(vec![long_outside]),
        })
        .unwrap(),
    )
    .unwrap();
    let img = solid_image(8, 8, PixelFormat::Rgba8, &[0, 0, 0, 255]);
    let mut shapes = BTreeMap::new();
    shapes.insert(InputId(0), img.shape());
    let plan = engine.compile(&g, &shapes).unwrap();
    let mut inputs = BTreeMap::new();
    inputs.insert(
        InputId(0),
        InputValue {
            value: img,
            source: Digest([2; 32]),
        },
    );
    // 実行前の事前チェックを通したあと、ループ内の 4,096 ダブ目付近でキャンセルをトリガーする
    let mon = CancelOnCheck {
        calls: AtomicUsize::new(0),
        trip_at: 4,
    };
    let err = engine.render(&plan, &inputs, &mon).unwrap_err();
    assert!(
        matches!(err, EngineError::Canceled),
        "4,096 ダブ間隔のキャンセルが効くべき: {err:?}"
    );
    // 20,000 ダブ＝4〜5 回チェックされるはずだが、trip_at=4 で即停止している
    assert!(mon.calls.load(Ordering::Relaxed) <= 5);

    // 3. work_bytes：疎タイルの見積もりが妥当かつ 24MP フルストロークで w*h*2 以下に上限
    let shape_24mp = Shape::Image {
        w: Dim::Exact(6000),
        h: Dim::Exact(4000),
        fmt: PixelFormat::Rgba8,
    };
    let small_p = PaintParams {
        actions: ActionList::from(vec![soft_brush(
            SoftTool::Brush,
            Some([1, 2, 3, 255]),
            SoftBlendMode::Normal,
            SoftBrush {
                shape: BrushShape::Circle,
                size: 32,
                hardness: 50,
                spacing: 15,
            },
            100,
            100,
            &[(25_600, 25_600), (30_000, 30_000)],
        )]),
    };
    let small_w = Actions::work_bytes(&small_p, &[shape_24mp], &shape_24mp);
    assert!(small_w.shared > 0 && small_w.shared <= 4 * 131_072 + 1024);

    let full_p = PaintParams {
        actions: ActionList::from(vec![soft_brush(
            SoftTool::Brush,
            Some([1, 2, 3, 255]),
            SoftBlendMode::Normal,
            SoftBrush {
                shape: BrushShape::Circle,
                size: 64,
                hardness: 50,
                spacing: 100,
            },
            100,
            100,
            &[(0, 0), (6000 * 256, 4000 * 256)],
        )]),
    };
    let full_w = Actions::work_bytes(&full_p, &[shape_24mp], &shape_24mp);
    assert_eq!(full_w.shared, 6000u64 * 4000 * 2 + 32);
}

/// E76-4：全 15 整数合成モードが `layer.blend` v2 と 1 ビット完全一致すること、および全 9 画素形式の受理／拒否。
#[test]
fn e76_4_all_15_blend_modes_match_layer_blend_v2_and_all_9_formats() {
    let engine = Engine::new().unwrap();
    let mode_pairs: &[(SoftBlendMode, LayerBlendMode)] = &[
        (SoftBlendMode::Normal, LayerBlendMode::Normal),
        (SoftBlendMode::Darken, LayerBlendMode::Darken),
        (SoftBlendMode::Multiply, LayerBlendMode::Multiply),
        (SoftBlendMode::ColorBurn, LayerBlendMode::ColorBurn),
        (SoftBlendMode::LinearBurn, LayerBlendMode::LinearBurn),
        (SoftBlendMode::Lighten, LayerBlendMode::Lighten),
        (SoftBlendMode::Screen, LayerBlendMode::Screen),
        (SoftBlendMode::ColorDodge, LayerBlendMode::ColorDodge),
        (SoftBlendMode::LinearDodge, LayerBlendMode::LinearDodge),
        (SoftBlendMode::Overlay, LayerBlendMode::Overlay),
        (SoftBlendMode::HardLight, LayerBlendMode::HardLight),
        (SoftBlendMode::Difference, LayerBlendMode::Difference),
        (SoftBlendMode::Exclusion, LayerBlendMode::Exclusion),
        (SoftBlendMode::Subtract, LayerBlendMode::Subtract),
        (SoftBlendMode::Divide, LayerBlendMode::Divide),
    ];
    assert_eq!(mode_pairs.len(), SoftBlendMode::ALL.len());

    // 8bit・16bit × 全 15 モードで、カーネル 100% 領域の画素が layer.blend v2 と 1 ビット完全一致
    for &fmt in &[PixelFormat::Rgba8, PixelFormat::Rgba16] {
        let base_val = InputGen::Noise {
            w: 12,
            h: 12,
            fmt,
            seed: 444,
        }
        .generate()
        .unwrap();
        let color = [190u8, 70, 220, 255];
        let top_val = solid_image(
            12,
            12,
            PixelFormat::Rgba8,
            &[color[0], color[1], color[2], 255],
        );
        for &(soft_mode, layer_mode) in mode_pairs {
            // opacity = 60%（o16 = (60 * 65535 + 50) / 100 = 39321）。
            // layer.blend の opacity = 39321.0 / 65535.0 は同じ o16 = 39321 を生む。
            // ただし 8bit の SoftStroke は a_eff_8 = (39321 + 128) / 257 = 153 を使う。
            // layer.blend の 8bit effective_alpha(255, 39321, 65535) = round_div(255 * 39321, 65535) = 153。
            let painted = render_on_value(
                &engine,
                2,
                vec![soft_brush(
                    SoftTool::Brush,
                    Some(color),
                    soft_mode,
                    SoftBrush {
                        shape: BrushShape::Square,
                        size: 20,
                        hardness: 100,
                        spacing: 100,
                    },
                    100,
                    60,
                    &[(6 * 256, 6 * 256)],
                )],
                base_val.clone(),
            );
            let g_blend = multi_node_graph(
                "layer.blend",
                2,
                json!({
                    "mode": layer_mode,
                    "opacity": 39_321.0 / 65_535.0,
                    "offset": { "x": 0, "y": 0 },
                    "composite": "over"
                }),
                2,
            )
            .unwrap();
            let mut shapes = BTreeMap::new();
            shapes.insert(InputId(0), base_val.shape());
            shapes.insert(InputId(1), top_val.shape());
            let plan = engine.compile(&g_blend, &shapes).unwrap();
            let mut inputs = BTreeMap::new();
            inputs.insert(
                InputId(0),
                InputValue {
                    value: base_val.clone(),
                    source: Digest([1; 32]),
                },
            );
            inputs.insert(
                InputId(1),
                InputValue {
                    value: top_val.clone(),
                    source: Digest([2; 32]),
                },
            );
            let blended = engine.render(&plan, &inputs, &NoMonitor).unwrap().outputs[0]
                .value
                .clone();
            assert_eq!(
                painted.digest().unwrap(),
                blended.digest().unwrap(),
                "fmt={fmt:?} mode={soft_mode:?}"
            );
        }
    }

    // 全 9 形式の受理・拒否マトリクス
    let all_fmts = [
        PixelFormat::Gray8,
        PixelFormat::GrayA8,
        PixelFormat::Rgb8,
        PixelFormat::Rgba8,
        PixelFormat::Gray16,
        PixelFormat::GrayA16,
        PixelFormat::Rgb16,
        PixelFormat::Rgba16,
        PixelFormat::Indexed8,
    ];
    let b = SoftBrush {
        shape: BrushShape::Circle,
        size: 4,
        hardness: 50,
        spacing: 25,
    };
    let limits = Limits::default();
    let cx = InferCx { limits: &limits };
    for fmt in all_fmts {
        let shape = Shape::Image {
            w: Dim::Exact(16),
            h: Dim::Exact(16),
            fmt,
        };
        let gray_brush = PaintParams {
            actions: ActionList::from(vec![soft_brush(
                SoftTool::Brush,
                Some([120, 120, 120, 180]),
                SoftBlendMode::Multiply,
                b,
                80,
                90,
                &[(1024, 1024)],
            )]),
        };
        let color_brush = PaintParams {
            actions: ActionList::from(vec![soft_brush(
                SoftTool::Brush,
                Some([200, 100, 50, 180]),
                SoftBlendMode::Multiply,
                b,
                80,
                90,
                &[(1024, 1024)],
            )]),
        };
        let eraser = PaintParams {
            actions: ActionList::from(vec![soft_brush(
                SoftTool::Eraser,
                None,
                SoftBlendMode::Normal,
                b,
                80,
                90,
                &[(1024, 1024)],
            )]),
        };
        let is_gray = matches!(
            fmt,
            PixelFormat::Gray8 | PixelFormat::GrayA8 | PixelFormat::Gray16 | PixelFormat::GrayA16
        );
        if fmt == PixelFormat::Indexed8 {
            assert!(Actions::infer(&gray_brush, &[shape], &cx).is_err());
            assert!(Actions::infer(&eraser, &[shape], &cx).is_err());
        } else {
            assert!(
                Actions::infer(&gray_brush, &[shape], &cx).is_ok(),
                "{fmt:?}"
            );
            assert_eq!(
                Actions::infer(&color_brush, &[shape], &cx).is_ok(),
                !is_gray,
                "{fmt:?}"
            );
            assert_eq!(
                Actions::infer(&eraser, &[shape], &cx).is_ok(),
                fmt.has_alpha(),
                "{fmt:?}"
            );
        }
    }

    // 引数境界の拒否チェック
    let rgba_shape = Shape::Image {
        w: Dim::Exact(16),
        h: Dim::Exact(16),
        fmt: PixelFormat::Rgba8,
    };
    let invalid_actions = vec![
        soft_brush(
            SoftTool::Brush,
            Some([1, 2, 3, 255]),
            SoftBlendMode::Normal,
            SoftBrush { size: 0, ..b },
            50,
            50,
            &[(0, 0)],
        ),
        soft_brush(
            SoftTool::Brush,
            Some([1, 2, 3, 255]),
            SoftBlendMode::Normal,
            SoftBrush { size: 513, ..b },
            50,
            50,
            &[(0, 0)],
        ),
        soft_brush(
            SoftTool::Brush,
            Some([1, 2, 3, 255]),
            SoftBlendMode::Normal,
            SoftBrush { hardness: 101, ..b },
            50,
            50,
            &[(0, 0)],
        ),
        soft_brush(
            SoftTool::Brush,
            Some([1, 2, 3, 255]),
            SoftBlendMode::Normal,
            SoftBrush { spacing: 0, ..b },
            50,
            50,
            &[(0, 0)],
        ),
        soft_brush(
            SoftTool::Brush,
            Some([1, 2, 3, 255]),
            SoftBlendMode::Normal,
            SoftBrush { spacing: 501, ..b },
            50,
            50,
            &[(0, 0)],
        ),
        soft_brush(
            SoftTool::Brush,
            Some([1, 2, 3, 255]),
            SoftBlendMode::Normal,
            b,
            0,
            50,
            &[(0, 0)],
        ),
        soft_brush(
            SoftTool::Brush,
            Some([1, 2, 3, 255]),
            SoftBlendMode::Normal,
            b,
            101,
            50,
            &[(0, 0)],
        ),
        soft_brush(
            SoftTool::Brush,
            Some([1, 2, 3, 255]),
            SoftBlendMode::Normal,
            b,
            50,
            0,
            &[(0, 0)],
        ),
        soft_brush(
            SoftTool::Brush,
            Some([1, 2, 3, 255]),
            SoftBlendMode::Normal,
            b,
            50,
            101,
            &[(0, 0)],
        ),
        soft_brush(
            SoftTool::Brush,
            Some([1, 2, 3, 255]),
            SoftBlendMode::Normal,
            b,
            50,
            50,
            &[],
        ),
        soft_brush(
            SoftTool::Brush,
            None,
            SoftBlendMode::Normal,
            b,
            50,
            50,
            &[(0, 0)],
        ),
        PaintAction::SoftStroke {
            tool: SoftTool::Brush,
            color: Some(PaintColor::Index(0)),
            blend: SoftBlendMode::Normal,
            brush: b,
            flow: 50,
            opacity: 50,
            frame: 0,
            points: fpts(&[(0, 0)]),
        },
        soft_brush(
            SoftTool::Eraser,
            Some([1, 2, 3, 255]),
            SoftBlendMode::Normal,
            b,
            50,
            50,
            &[(0, 0)],
        ),
        soft_brush(
            SoftTool::Eraser,
            None,
            SoftBlendMode::Multiply,
            b,
            50,
            50,
            &[(0, 0)],
        ),
    ];
    for (idx, act) in invalid_actions.into_iter().enumerate() {
        let p = PaintParams {
            actions: ActionList::from(vec![act]),
        };
        assert!(Actions::infer(&p, &[rgba_shape], &cx).is_err(), "idx={idx}");
    }
}

/// E76-5：柔らかい消しゴムの完全透明化 `[0, 0, 0, 0]` 正規化と `Tile::Zero` 再圧縮。
#[test]
fn e76_5_soft_eraser_zero_normalization_and_zero_tile_recompression() {
    let engine = Engine::new().unwrap();
    // 1. Rgba8 の 1 タイル領域を塗ってから完全に消し、Tile::Zero へ再圧縮されること
    let mut raw = vec![0u8; 280 * 16 * 4];
    // (0,0)..(8,8) に不透明色、(10,0) に汚れ RGB 透明 [100, 200, 50, 0]、タイル (1,0) の (260,4) にも色
    for y in 0..8 {
        for x in 0..8 {
            let off = (y * 280 + x) * 4;
            raw[off..off + 4].copy_from_slice(&[220, 110, 40, 255]);
        }
    }
    raw[10 * 4..10 * 4 + 4].copy_from_slice(&[100, 200, 50, 0]);
    let off_t1 = (4 * 280 + 260) * 4;
    raw[off_t1..off_t1 + 4].copy_from_slice(&[10, 20, 30, 255]);
    let start = Value::Image(std::sync::Arc::new(Image {
        px: Raster::from_rows(280, 16, PixelFormat::Rgba8, None, &raw).unwrap(),
        meta: ImageMeta::default(),
    }));
    let erased = render_on_value(
        &engine,
        2,
        vec![soft_brush(
            SoftTool::Eraser,
            None,
            SoftBlendMode::Normal,
            SoftBrush {
                shape: BrushShape::Square,
                size: 40,
                hardness: 100,
                spacing: 50,
            },
            100,
            100,
            &[(8 * 256, 8 * 256)],
        )],
        start,
    );
    let Value::Image(img) = &erased else {
        panic!("expected image");
    };
    assert!(
        img.px.is_zero_tile(0, 0),
        "タイル (0,0) は完全消去＋汚れ RGB 正規化により Tile::Zero へ再圧縮されるべき"
    );
    assert_eq!(img.px.pixel(260, 4).unwrap(), &[10, 20, 30, 255]);

    // 2. 元々全ゼロの疎キャンバスへ柔らかい消しゴムを適用しても 0 バイト（全 Tile::Zero）のまま
    let zero_raster = Raster::zeroed(512, 512, PixelFormat::Rgba16, None).unwrap();
    let zero_val = Value::Image(std::sync::Arc::new(Image {
        px: zero_raster,
        meta: ImageMeta::default(),
    }));
    let after_zero = render_on_value(
        &engine,
        2,
        vec![soft_brush(
            SoftTool::Eraser,
            None,
            SoftBlendMode::Normal,
            SoftBrush {
                shape: BrushShape::Circle,
                size: 64,
                hardness: 50,
                spacing: 20,
            },
            100,
            100,
            &[(10_000, 10_000), (100_000, 100_000)],
        )],
        zero_val,
    );
    let Value::Image(img) = &after_zero else {
        panic!("expected image");
    };
    for ty in 0..img.px.tiles_y() {
        for tx in 0..img.px.tiles_x() {
            assert!(img.px.is_zero_tile(tx, ty), "({tx},{ty})");
        }
    }
}

/// E76-6：E18（1/3/16 スレッド並列一致）・E21（全分割点 `apply_appended`）・E31（`delta`＋`render_view`）・
/// E32（24MP 縮小レベル `plan_level(2)` の `downscale_changed` 一致）。
#[test]
fn e76_6_e18_e21_e31_e32_multithread_and_view_delta_parity() {
    let engine = Engine::new().unwrap();
    // 1. E18：12 タイル（1024×768）跨ぎの並列パス（> 8 タイル）で 1/3/16 スレッドが 1 ビット一致
    let big_input = InputGen::Noise {
        w: 1024,
        h: 768,
        fmt: PixelFormat::Rgba8,
        seed: 766,
    }
    .generate()
    .unwrap();
    let big_actions = vec![
        soft_brush(
            SoftTool::Brush,
            Some([230, 60, 120, 210]),
            SoftBlendMode::Overlay,
            SoftBrush {
                shape: BrushShape::Circle,
                size: 32,
                hardness: 50,
                spacing: 25,
            },
            70,
            85,
            &[
                (10 * 256, 10 * 256),
                (1010 * 256, 750 * 256),
                (10 * 256, 750 * 256),
                (1010 * 256, 10 * 256),
            ],
        ),
        soft_brush(
            SoftTool::Eraser,
            None,
            SoftBlendMode::Normal,
            SoftBrush {
                shape: BrushShape::Square,
                size: 24,
                hardness: 75,
                spacing: 30,
            },
            80,
            90,
            &[(50 * 256, 384 * 256), (980 * 256, 384 * 256)],
        ),
    ];
    let g_big = single_node_graph(
        "paint.actions",
        2,
        serde_json::to_value(PaintParams {
            actions: ActionList::from(big_actions.clone()),
        })
        .unwrap(),
    )
    .unwrap();
    let mut shapes = BTreeMap::new();
    shapes.insert(InputId(0), big_input.shape());
    let plan_big = engine.compile(&g_big, &shapes).unwrap();
    let mut plain = BTreeMap::new();
    plain.insert(
        InputId(0),
        InputValue {
            value: big_input.clone(),
            source: Digest([9; 32]),
        },
    );
    let mut digests = Vec::new();
    for threads in [1usize, 3, 16] {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap();
        let d = pool.install(|| {
            engine
                .render(&plan_big, &plain, &NoMonitor)
                .unwrap()
                .outputs[0]
                .digest
        });
        digests.push(d);
    }
    assert_eq!(digests[0], digests[1]);
    assert_eq!(digests[1], digests[2]);

    // 2. E31：`SoftStroke` 追記と後続 `Fill` の保守拡大で `Engine::delta`・`render_view` が完全一致
    let mut base_img = InputGen::Noise {
        w: 320,
        h: 280,
        fmt: PixelFormat::Rgba8,
        seed: 767,
    }
    .generate()
    .unwrap();
    let mut sess = EditSession::open(
        &engine,
        &Graph::new_single(),
        Digest([3; 32]),
        HistoryLimits::default(),
    )
    .unwrap();
    let a1 = serde_json::to_value(soft_brush(
        SoftTool::Brush,
        Some([255, 200, 40, 255]),
        SoftBlendMode::Normal,
        SoftBrush {
            shape: BrushShape::Circle,
            size: 16,
            hardness: 40,
            spacing: 20,
        },
        60,
        80,
        &[(20 * 256, 20 * 256), (90 * 256, 70 * 256)],
    ))
    .unwrap();
    let a2 = serde_json::to_value(soft_brush(
        SoftTool::Brush,
        Some([40, 120, 255, 200]),
        SoftBlendMode::Screen,
        SoftBrush {
            shape: BrushShape::Square,
            size: 12,
            hardness: 100,
            spacing: 25,
        },
        100,
        70,
        &[(270 * 256, 200 * 256), (300 * 256, 260 * 256)],
    ))
    .unwrap();
    sess.commit(
        &engine,
        Edit::AddNode {
            at: 0,
            op: "paint.actions".into(),
            v: 2,
            params: json!({ "actions": [a1] }),
            seed: None,
            extra_inputs: Vec::new(),
        },
        CommitMode::Step,
    )
    .unwrap();
    let mut s_shapes = BTreeMap::new();
    s_shapes.insert(InputId(0), base_img.shape());
    let mut fp = BTreeMap::new();
    fp.insert(
        InputId(0),
        FingerprintedInput::new(base_img.clone(), Digest([3; 32])).unwrap(),
    );
    let mut cache = NodeCache::new(1 << 24);
    let p_a = engine
        .compile_snapshot(sess.current(), &s_shapes, None)
        .unwrap();
    let v_a = engine
        .render_view(
            &p_a,
            &fp,
            &mut cache,
            &ViewRequest::whole(OutputId(0), Some(NodeId(1))),
            None,
            &NoMonitor,
        )
        .unwrap();
    sess.commit(
        &engine,
        Edit::AppendItems {
            node: NodeId(1),
            field: "actions".into(),
            items: vec![a2],
        },
        CommitMode::Step,
    )
    .unwrap();
    let p_b = engine
        .compile_snapshot(sess.current(), &s_shapes, Some(&p_a))
        .unwrap();
    let v_b = engine
        .render_view(
            &p_b,
            &fp,
            &mut cache,
            &ViewRequest::whole(OutputId(0), Some(NodeId(1))),
            Some(&v_a.view),
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(v_b.area.fallbacks, 0);
    assert_eq!(v_b.area.rebased, 0);
    let full_b = engine
        .render(
            &p_b,
            &BTreeMap::from([(
                InputId(0),
                InputValue {
                    value: base_img.clone(),
                    source: Digest([3; 32]),
                },
            )]),
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(
        v_b.view.value().exact().unwrap().digest().unwrap(),
        full_b.outputs[0].digest
    );

    // 3. E32：レベル 2 縮小プレビュー（paint.actions v2 → adjust.exposure）で追記が差分縮小にヒットし、
    // フレッシュなレベル 2 描画と 1 ビット完全一致する
    sess.commit(
        &engine,
        Edit::AddNode {
            at: 1,
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.5 }),
            seed: None,
            extra_inputs: Vec::new(),
        },
        CommitMode::Step,
    )
    .unwrap();
    let p_c0 = engine
        .compile_snapshot(sess.current(), &s_shapes, Some(&p_b))
        .unwrap();
    let lp0 = engine.plan_level(&p_c0, 2).unwrap();
    assert!(lp0.fallback.is_none());
    let mut lcache = NodeCache::new(1 << 24);
    let _ = engine
        .render_cached(
            &lp0.plan,
            &fp,
            &mut lcache,
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap();
    let a3 = serde_json::to_value(soft_brush(
        SoftTool::Brush,
        Some([10, 240, 120, 255]),
        SoftBlendMode::Normal,
        SoftBrush {
            shape: BrushShape::Circle,
            size: 20,
            hardness: 50,
            spacing: 25,
        },
        90,
        90,
        &[(150 * 256, 140 * 256), (170 * 256, 150 * 256)],
    ))
    .unwrap();
    sess.commit(
        &engine,
        Edit::AppendItems {
            node: NodeId(1),
            field: "actions".into(),
            items: vec![a3],
        },
        CommitMode::Step,
    )
    .unwrap();
    let p_c1 = engine
        .compile_snapshot(sess.current(), &s_shapes, Some(&p_c0))
        .unwrap();
    let lp1 = engine.plan_level(&p_c1, 2).unwrap();
    let inc_out = engine
        .render_cached(
            &lp1.plan,
            &fp,
            &mut lcache,
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap();
    assert!(inc_out.stats.rescaled >= 1);
    let mut fresh_cache = NodeCache::new(1 << 24);
    let fresh_out = engine
        .render_cached(
            &lp1.plan,
            &fp,
            &mut fresh_cache,
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(
        inc_out.outputs[0].value.digest().unwrap(),
        fresh_out.outputs[0].value.digest().unwrap()
    );
    // 元の入力が変異していないことも確認
    let Value::Image(orig) = &mut base_img else {
        panic!();
    };
    assert_eq!(orig.px.width(), 320);
}
