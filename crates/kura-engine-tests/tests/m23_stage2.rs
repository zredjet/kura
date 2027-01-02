//! M23 段 2 受け入れテスト（E77・E18・E21・E25・E31・E32。docs/editing.md §23.3・§17）。
//!
//! - E77-1：`Op::migrate(1)` の `gradient` 拒否、`dither` 省略時既定 `true`、`Op::numeric_for` の `Angular` のみ `Float` 分離。
//! - E77-2：線形・円形・角度の位置算出・縮退 `start == end`・極端遠方 `u128` 座標・`-π/+π` 連続性。
//! - E77-3：多点ストップ（2〜32 点・端クランプ・3 点同位置ハードステップ・透明ストップ黒フリンジ防止・`a16 == 0 => [0,0,0,0]` 正規化・引数境界拒否）。
//! - E77-4：凍結 64×64 ブルーノイズ RPDF ディザ（純黒／純白／全フラット色 0% 斑点・正中間 50.0% 無偏・RGB 輝度相関・アルファ非ディザ・バンディング抑制）。
//! - E77-5：全 9 画素形式（不透明形式の半透明ストップ合成・`Gray*` 非灰色拒否・`Indexed8` 拒否）・全 15 合成モード vs `layer.blend` v2 1 ビット一致・トリム `Frames` キャンバス座標。
//! - E77-6：E18（1/3/16 スレッド完全一致）・E21（`apply == apply_appended`）・E25（`MAX_PAINT_WORK`・`work_bytes`・途中キャンセル）・E31（`render_view`）・E32（`plan_level(2)`）。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use kura_engine::doc::{Graph, InputId, NodeId, OutputId};
use kura_engine::geom::{FIXED_COORD_LIMIT, FIXED_SCALE, IPoint, IRect, Size};
use kura_engine::monitor::{Monitor, NoMonitor};
use kura_engine::op::{Numeric, Op};
use kura_engine::ops::paint::actions::{Actions, MAX_PAINT_WORK, PaintParams};
use kura_engine::paint::gradient::{gradient_t, sample_stops_16};
use kura_engine::paint::{
    ActionList, BLUE_NOISE_64, BrushShape, FixedPointList, GradientKind, GradientStop,
    MAX_GRADIENT_STOPS, PaintAction, PaintColor, SoftBlendMode, SoftBrush, SoftTool,
};
use kura_engine::render::cache::{FingerprintedInput, NodeCache, RenderOptions};
use kura_engine::render::region::{Area, Rects};
use kura_engine::render::view::ViewRequest;
use kura_engine::render::{Engine, InputValue};
use kura_engine::session::{CommitMode, Edit, EditSession, HistoryLimits};
use kura_engine::shape::{Dim, Shape};
use kura_engine::testgen::InputGen;
use kura_engine::value::{Frame, Frames, Image, ImageMeta, PixelFormat, Raster, Value};
use kura_engine::{Digest, EngineError, IssueCode};
use kura_test_support::testing::multi_node_graph;
use serde_json::json;

#[allow(clippy::too_many_arguments)]
fn grad_action(
    kind: GradientKind,
    start: (i64, i64),
    end: (i64, i64),
    stops: Vec<GradientStop>,
    opacity: u8,
    blend: SoftBlendMode,
    dither: bool,
    frame: u32,
) -> PaintAction {
    PaintAction::Gradient {
        kind,
        start: IPoint {
            x: start.0,
            y: start.1,
        },
        end: IPoint { x: end.0, y: end.1 },
        stops,
        opacity,
        blend,
        dither,
        frame,
    }
}

fn fp(x: i64, y: i64) -> (i64, i64) {
    (x * FIXED_SCALE, y * FIXED_SCALE)
}

fn solid_image(w: u32, h: u32, fmt: PixelFormat, pixel: &[u8]) -> Value {
    let mut rows = Vec::with_capacity(w as usize * h as usize * pixel.len());
    for _ in 0..(w * h) {
        rows.extend_from_slice(pixel);
    }
    let px = Raster::from_rows(w, h, fmt, None, &rows).unwrap();
    Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta::default(),
    }))
}

fn zero_image(w: u32, h: u32, fmt: PixelFormat) -> Value {
    let px = Raster::zeroed(w, h, fmt, None).unwrap();
    Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta::default(),
    }))
}

fn assert_all_zero_tiles(px: &Raster, label: &str) {
    for ty in 0..px.tiles_y() {
        for tx in 0..px.tiles_x() {
            assert!(px.is_zero_tile(tx, ty), "{label}: ({tx},{ty})");
        }
    }
}

fn read_image_bytes(v: &Value) -> Vec<u8> {
    let Value::Image(img) = v else {
        panic!("画像ではありません");
    };
    let len = img.px.width() as usize * img.px.height() as usize * img.px.bpp();
    let mut out = vec![0u8; len];
    img.px
        .read_rect(IRect::new(0, 0, img.px.width(), img.px.height()), &mut out)
        .unwrap();
    out
}

fn render_actions(engine: &Engine, input: Value, actions: Vec<PaintAction>) -> Value {
    let mut g = Graph::new_single();
    g.push_linear(
        Actions::ID,
        Actions::VERSION,
        serde_json::to_value(PaintParams {
            actions: ActionList::from(actions),
        })
        .unwrap(),
        0,
    )
    .unwrap();
    let mut shapes = BTreeMap::new();
    shapes.insert(InputId(0), input.shape());
    let plan = engine.compile(&g, &shapes).unwrap();
    let mut vals = BTreeMap::new();
    vals.insert(
        InputId(0),
        InputValue {
            value: input,
            source: Digest([7; 32]),
        },
    );
    let out = engine.render(&plan, &vals, &NoMonitor).unwrap();
    out.outputs[0].value.clone()
}

/// E77-1：`Op::migrate(1)` の `gradient` 拒否、`dither` 省略時既定 `true`、`Op::numeric_for` の `Angular` のみ `Float`。
#[test]
fn e77_1_migrate_v1_rejects_gradient_and_numeric_for_splits_angular() {
    let engine = Engine::new().unwrap();
    let input = solid_image(16, 16, PixelFormat::Rgba8, &[10, 20, 30, 255]);
    let mut shapes = BTreeMap::new();
    shapes.insert(InputId(0), input.shape());

    // 1. v1 に "gradient" が混入していたら Op::migrate(1) が UnknownVersion で拒否
    let g_action = grad_action(
        GradientKind::Linear,
        fp(0, 0),
        fp(16, 0),
        vec![
            GradientStop {
                pos: 0,
                color: [255, 0, 0, 255],
            },
            GradientStop {
                pos: 65_535,
                color: [0, 0, 255, 255],
            },
        ],
        100,
        SoftBlendMode::Normal,
        true,
        0,
    );
    let mut bad_v1 = Graph::new_single();
    bad_v1
        .push_linear(
            Actions::ID,
            1,
            json!({ "actions": [serde_json::to_value(&g_action).unwrap()] }),
            0,
        )
        .unwrap();
    let Err(issues) = engine.compile(&bad_v1, &shapes) else {
        panic!("v1 の gradient 混入はエラーになるべき");
    };
    assert!(
        issues.0.iter().any(|i| i.code == IssueCode::UnknownVersion),
        "v1 の gradient 混入は UnknownVersion になるべき: {issues:?}"
    );

    // 2. dither 省略 JSON は既定 true と 1 ビット完全一致
    let omitted_json = json!({
        "actions": [{
            "type": "gradient",
            "kind": "linear",
            "start": { "x": 0, "y": 0 },
            "end": { "x": 16 * FIXED_SCALE, "y": 0 },
            "stops": [
                { "pos": 0, "color": [10, 20, 30, 255] },
                { "pos": 65535, "color": [200, 210, 220, 255] }
            ],
            "opacity": 100,
            "blend": "normal",
            "frame": 0
        }]
    });
    let parsed: PaintParams = serde_json::from_value(omitted_json).unwrap();
    match parsed.actions.get(0).unwrap() {
        PaintAction::Gradient { dither, .. } => assert!(*dither, "dither 省略時は true 既定"),
        other => panic!("Gradient ではありません: {other:?}"),
    }

    // 3. Op::numeric_for：Linear / Radial は Exact、Angular を 1 つでも含めば Float
    let mk = |kind| {
        grad_action(
            kind,
            fp(0, 0),
            fp(10, 10),
            vec![
                GradientStop {
                    pos: 0,
                    color: [0, 0, 0, 255],
                },
                GradientStop {
                    pos: 65_535,
                    color: [255, 255, 255, 255],
                },
            ],
            100,
            SoftBlendMode::Normal,
            true,
            0,
        )
    };
    let linear = mk(GradientKind::Linear);
    let radial = mk(GradientKind::Radial);
    let angular = mk(GradientKind::Angular);
    assert_eq!(
        Actions::numeric_for(&PaintParams {
            actions: ActionList::from(vec![linear.clone()]),
        }),
        Numeric::Exact
    );
    assert_eq!(
        Actions::numeric_for(&PaintParams {
            actions: ActionList::from(vec![radial.clone()]),
        }),
        Numeric::Exact
    );
    assert_eq!(
        Actions::numeric_for(&PaintParams {
            actions: ActionList::from(vec![linear.clone(), radial]),
        }),
        Numeric::Exact
    );
    assert_eq!(
        Actions::numeric_for(&PaintParams {
            actions: ActionList::from(vec![angular.clone()]),
        }),
        Numeric::Float
    );
    assert_eq!(
        Actions::numeric_for(&PaintParams {
            actions: ActionList::from(vec![linear, angular]),
        }),
        Numeric::Float
    );
}

/// E77-2：線形・円形・角度の位置算出・縮退 `start == end`・極端遠方 `u128` 座標・`-π/+π` 境界連続性。
#[test]
fn e77_2_linear_radial_angular_positions_and_degenerate_cases() {
    let engine = Engine::new().unwrap();
    let stops = vec![
        GradientStop {
            pos: 0,
            color: [255, 0, 0, 255],
        },
        GradientStop {
            pos: 65_535,
            color: [0, 0, 255, 255],
        },
    ];

    // 1. 縮退ケース（start == end）
    // Linear: t = 0（stops[0] = 赤）、Radial: t = 65535（stops.last() = 青）、Angular: t = 0（stops[0] = 赤）
    for (kind, expected_rgba) in [
        (GradientKind::Linear, [255u8, 0, 0, 255]),
        (GradientKind::Radial, [0u8, 0, 255, 255]),
        (GradientKind::Angular, [255u8, 0, 0, 255]),
    ] {
        let out = render_actions(
            &engine,
            zero_image(12, 10, PixelFormat::Rgba8),
            vec![grad_action(
                kind,
                fp(5, 5),
                fp(5, 5),
                stops.clone(),
                100,
                SoftBlendMode::Normal,
                false,
                0,
            )],
        );
        let bytes = read_image_bytes(&out);
        for &px in bytes.as_chunks::<4>().0 {
            assert_eq!(px, expected_rgba, "縮退 {kind:?}");
        }
    }

    // 2. Angular の 4 方位・中心画素・-π/+π 跨ぎの単調連続性
    let center = IPoint {
        x: 10 * FIXED_SCALE + 128,
        y: 10 * FIXED_SCALE + 128,
    };
    let right = IPoint {
        x: 20 * FIXED_SCALE + 128,
        y: 10 * FIXED_SCALE + 128,
    };
    // 中心画素（px == py == 0）は t = 0
    assert_eq!(gradient_t(GradientKind::Angular, center, right, 10, 10), 0);
    // 右 (+x) = 0° -> 0, 下 (+y) = 90° -> ~16384, 左 (-x) = 180° -> ~32768, 上 (-y) = 270° -> ~49151
    assert_eq!(gradient_t(GradientKind::Angular, center, right, 15, 10), 0);
    assert!(
        gradient_t(GradientKind::Angular, center, right, 10, 15).abs_diff(16_384) <= 1,
        "90°"
    );
    assert!(
        gradient_t(GradientKind::Angular, center, right, 5, 10).abs_diff(32_768) <= 1,
        "180°"
    );
    assert!(
        gradient_t(GradientKind::Angular, center, right, 10, 5).abs_diff(49_151) <= 1,
        "270°"
    );
    // 基準方向を左 (-x) に置いたとき、-π/+π 境界（左側のすぐ上・すぐ下）で破綻しないこと
    let left = IPoint {
        x: 128,
        y: 10 * FIXED_SCALE + 128,
    };
    assert_eq!(gradient_t(GradientKind::Angular, center, left, 5, 10), 0);
    // 左から反時計回りに少し上 (-x, -y 方向は a = -π + ε, a0 = π -> delta = -2π + ε + 2π = ε -> 小さい正の t)
    let t_just_above_left = gradient_t(GradientKind::Angular, center, left, 0, 9);
    let t_just_below_left = gradient_t(GradientKind::Angular, center, left, 0, 11);
    assert!(
        t_just_above_left > 0 && t_just_above_left < 3_000,
        "左直上: {t_just_above_left}"
    );
    assert!(
        t_just_below_left > 62_000,
        "左直下（1周手前）: {t_just_below_left}"
    );

    // 3. 極端遠方座標（±FIXED_COORD_LIMIT、`u128` 汎用パス強制）でもあふれず `gradient_t` と一致
    let far_start = IPoint {
        x: -FIXED_COORD_LIMIT,
        y: 0,
    };
    let far_end = IPoint {
        x: FIXED_COORD_LIMIT,
        y: 0,
    };
    for kind in [GradientKind::Linear, GradientKind::Radial] {
        let out = render_actions(
            &engine,
            zero_image(8, 8, PixelFormat::Rgba8),
            vec![grad_action(
                kind,
                (far_start.x, far_start.y),
                (far_end.x, far_end.y),
                stops.clone(),
                100,
                SoftBlendMode::Normal,
                false,
                0,
            )],
        );
        let bytes = read_image_bytes(&out);
        for y in 0..8 {
            for x in 0..8 {
                let t = gradient_t(kind, far_start, far_end, x, y);
                let c16 = sample_stops_16(&stops, t);
                let off = ((y * 8 + x) * 4) as usize;
                assert_eq!(
                    bytes[off..off + 4],
                    [
                        ((u64::from(c16[0]) + 128) / 257) as u8,
                        ((u64::from(c16[1]) + 128) / 257) as u8,
                        ((u64::from(c16[2]) + 128) / 257) as u8,
                        ((u64::from(c16[3]) + 128) / 257) as u8,
                    ],
                    "far {kind:?} ({x},{y})"
                );
            }
        }
    }
}

/// E77-3：多点ストップ（2〜32 点・端クランプ・3 点同位置ハードステップ・透明黒フリンジ防止・`a16==0` 正規化・境界拒否）。
#[test]
fn e77_3_multistop_clamping_hard_step_premul_and_zero_norm() {
    let engine = Engine::new().unwrap();
    let img = zero_image(16, 16, PixelFormat::Rgba8);
    let mut shapes = BTreeMap::new();
    shapes.insert(InputId(0), img.shape());

    let check_bad = |act: PaintAction, label: &str| {
        let mut g = Graph::new_single();
        g.push_linear(
            Actions::ID,
            Actions::VERSION,
            serde_json::to_value(PaintParams {
                actions: ActionList::from(vec![act]),
            })
            .unwrap(),
            0,
        )
        .unwrap();
        let Err(issues) = engine.compile(&g, &shapes) else {
            panic!("{label}: エラーになるべき");
        };
        assert!(
            issues.0.iter().any(|i| i.code == IssueCode::OutOfRange),
            "{label}: OutOfRange でない {issues:?}"
        );
    };

    let two_stops = vec![
        GradientStop {
            pos: 0,
            color: [255, 0, 0, 255],
        },
        GradientStop {
            pos: 65_535,
            color: [0, 0, 255, 255],
        },
    ];
    // 不正引数各種
    check_bad(
        grad_action(
            GradientKind::Linear,
            fp(0, 0),
            fp(10, 0),
            vec![two_stops[0]],
            100,
            SoftBlendMode::Normal,
            true,
            0,
        ),
        "ストップ 1 個",
    );
    check_bad(
        grad_action(
            GradientKind::Linear,
            fp(0, 0),
            fp(10, 0),
            (0..=MAX_GRADIENT_STOPS)
                .map(|i| GradientStop {
                    pos: (i as u16) * 1000,
                    color: [10, 20, 30, 255],
                })
                .collect(),
            100,
            SoftBlendMode::Normal,
            true,
            0,
        ),
        "ストップ 33 個",
    );
    check_bad(
        grad_action(
            GradientKind::Linear,
            fp(0, 0),
            fp(10, 0),
            vec![
                GradientStop {
                    pos: 40_000,
                    color: [0, 0, 0, 255],
                },
                GradientStop {
                    pos: 20_000,
                    color: [255, 255, 255, 255],
                },
            ],
            100,
            SoftBlendMode::Normal,
            true,
            0,
        ),
        "pos 非昇順",
    );
    check_bad(
        grad_action(
            GradientKind::Linear,
            fp(0, 0),
            fp(10, 0),
            two_stops.clone(),
            0,
            SoftBlendMode::Normal,
            true,
            0,
        ),
        "opacity = 0",
    );
    check_bad(
        grad_action(
            GradientKind::Linear,
            fp(0, 0),
            fp(10, 0),
            two_stops.clone(),
            101,
            SoftBlendMode::Normal,
            true,
            0,
        ),
        "opacity = 101",
    );
    check_bad(
        grad_action(
            GradientKind::Linear,
            (FIXED_COORD_LIMIT + 1, 0),
            fp(10, 0),
            two_stops.clone(),
            100,
            SoftBlendMode::Normal,
            true,
            0,
        ),
        "start 範囲外",
    );
    check_bad(
        grad_action(
            GradientKind::Linear,
            fp(0, 0),
            (0, -FIXED_COORD_LIMIT - 1),
            two_stops,
            100,
            SoftBlendMode::Normal,
            true,
            0,
        ),
        "end 範囲外",
    );

    // 32 個のストップ上限ちょうどは通る
    let stops32: Vec<GradientStop> = (0..MAX_GRADIENT_STOPS)
        .map(|i| GradientStop {
            pos: ((i as u32 * 65_535) / (MAX_GRADIENT_STOPS as u32 - 1)) as u16,
            color: [(i * 8) as u8, 128, (255 - i * 8) as u8, 255],
        })
        .collect();
    let _ = render_actions(
        &engine,
        zero_image(16, 4, PixelFormat::Rgba8),
        vec![grad_action(
            GradientKind::Linear,
            fp(0, 0),
            fp(16, 0),
            stops32,
            100,
            SoftBlendMode::Normal,
            true,
            0,
        )],
    );

    // 端クランプ（pos > 0・pos < 65535）＋3 点同位置ハードステップ（pos = 30_000 が 3 連続）
    let hard_stops = vec![
        GradientStop {
            pos: 10_000,
            color: [200, 10, 20, 255],
        },
        GradientStop {
            pos: 30_000,
            color: [255, 0, 0, 255],
        },
        GradientStop {
            pos: 30_000,
            color: [0, 255, 0, 255],
        },
        GradientStop {
            pos: 30_000,
            color: [0, 0, 255, 255],
        },
        GradientStop {
            pos: 50_000,
            color: [250, 240, 230, 255],
        },
    ];
    assert_eq!(
        sample_stops_16(&hard_stops, 0),
        [200 * 257, 10 * 257, 20 * 257, 65_535]
    );
    assert_eq!(
        sample_stops_16(&hard_stops, 10_000),
        [200 * 257, 10 * 257, 20 * 257, 65_535]
    );
    // 3 点同位置のちょうど 30_000 は後ろ側（青）をハード採用（ゼロ除算なし）
    assert_eq!(sample_stops_16(&hard_stops, 30_000), [0, 0, 65_535, 65_535]);
    // 29_999 は 1 つ目の 30_000（赤）へ向けて補間されていること（緑・青はほぼ 0）
    let just_before = sample_stops_16(&hard_stops, 29_999);
    assert!(
        just_before[0] > 65_000 && just_before[1] < 10 && just_before[2] < 10,
        "29_999 は赤直前: {just_before:?}"
    );
    // 50_000 以上は終端色クランプ
    assert_eq!(
        sample_stops_16(&hard_stops, 65_535),
        [250 * 257, 240 * 257, 230 * 257, 65_535]
    );

    // 透明ストップ黒フリンジ防止：純赤 [255,0,0,255] → 透明黒 [0,0,0,0]
    let fade_stops = vec![
        GradientStop {
            pos: 0,
            color: [255, 0, 0, 255],
        },
        GradientStop {
            pos: 65_535,
            color: [0, 0, 0, 0],
        },
    ];
    let faded = render_actions(
        &engine,
        zero_image(128, 4, PixelFormat::Rgba8),
        vec![grad_action(
            GradientKind::Linear,
            fp(0, 0),
            fp(100, 0),
            fade_stops,
            100,
            SoftBlendMode::Normal,
            true,
            0,
        )],
    );
    let bytes = read_image_bytes(&faded);
    let mut saw_semitransparent = false;
    let mut saw_transparent = false;
    for &px in bytes.as_chunks::<4>().0 {
        if px[3] == 0 {
            saw_transparent = true;
            assert_eq!(px, [0, 0, 0, 0], "透明画素は [0,0,0,0] 正規化必須");
        } else {
            if px[3] < 255 {
                saw_semitransparent = true;
            }
            assert_eq!(
                &px[0..3],
                &[255, 0, 0],
                "透明黒へのフェードで RGB が黒ずんではならない: {px:?}"
            );
        }
    }
    assert!(saw_semitransparent && saw_transparent);

    // 汚れ RGB 透明ストップ同士 → 全画素 [0,0,0,0] かつ全タイル Tile::Zero のまま
    let dirty_zero = render_actions(
        &engine,
        zero_image(300, 300, PixelFormat::Rgba8),
        vec![grad_action(
            GradientKind::Linear,
            fp(0, 0),
            fp(300, 0),
            vec![
                GradientStop {
                    pos: 0,
                    color: [255, 100, 50, 0],
                },
                GradientStop {
                    pos: 65_535,
                    color: [10, 200, 30, 0],
                },
            ],
            100,
            SoftBlendMode::Normal,
            true,
            0,
        )],
    );
    let Value::Image(img_z) = &dirty_zero else {
        panic!();
    };
    assert_all_zero_tiles(&img_z.px, "全透明ストップは Tile::Zero のまま（0 バイト）");
}

/// E77-4：凍結 64×64 ブルーノイズ RPDF ディザの統計不変条件とバンディング抑制。
#[test]
fn e77_4_blue_noise_dither_properties_and_banding_suppression() {
    let engine = Engine::new().unwrap();

    // 1. 純黒・純白・フラット色で斑点 0%
    for flat in [[0u8, 0, 0, 255], [255, 255, 255, 255], [128, 64, 200, 255]] {
        let out = render_actions(
            &engine,
            zero_image(128, 128, PixelFormat::Rgba8),
            vec![grad_action(
                GradientKind::Linear,
                fp(0, 0),
                fp(128, 0),
                vec![
                    GradientStop {
                        pos: 0,
                        color: flat,
                    },
                    GradientStop {
                        pos: 65_535,
                        color: flat,
                    },
                ],
                100,
                SoftBlendMode::Normal,
                true,
                0,
            )],
        );
        let bytes = read_image_bytes(&out);
        for &px in bytes.as_chunks::<4>().0 {
            assert_eq!(px, flat, "フラット色 {flat:?} に斑点が出てはならない");
        }
    }

    // 2. RGB 輝度相関（灰色グラデーションで全画素 r == g == b、色ノイズ 0）＋
    //    正中間無偏 50.0%（2048/4096）＋アルファ非ディザ
    //    64x64 全体で t が 32768 に固定されるよう、start/end を垂直に置き y 位置を 0.5 固定ではなく、
    //    全画素が t = 0 になる退化線形ではなく、pos=0..65535 の [100,100,100,100]->[101,101,101,101] を
    //    start=(-1000,0), end=(+1000,0) の中央列 x=0 に近い十分広い幅、あるいは pos=[0,65535] で
    //    sample_stops_16 が v16 = 257*100 + 128 となる exact 定数 t:
    //    横幅 128 px・縦 64 px のうち x=0..64 全てで t = 32768 にするため、y 軸垂直ではなく
    //    start = (0, -32768*256), end = (0, 32768*256) の場合 y = 0 行は t = 32768!
    //    さらにシンプルに 64x64 全面で x=0..64, y=0..64 を調べる：
    //    start = (-10_000_000*256, 0), end = (10_000_000*256, 0) なら x=0..64 全画素で
    //    dot/len^2 = 0.50000... -> t = 32768 exact!
    let far = 10_000_000i64 * FIXED_SCALE;
    for y in 0..64i64 {
        for x in 0..64i64 {
            assert_eq!(
                gradient_t(
                    GradientKind::Linear,
                    IPoint { x: -far, y: 0 },
                    IPoint { x: far, y: 0 },
                    x,
                    y
                ),
                32_768
            );
        }
    }
    // span = 257 (pos0 = 32640, pos1 = 32897) で t = 32768 (w1 = 128, w0 = 129) のとき、
    // 同一アルファの [100,100,100,200] -> [101,101,101,200] は厳密に v16 = 257 * 100 + 128 になる
    let mid_stops = vec![
        GradientStop {
            pos: 32_640,
            color: [100, 100, 100, 200],
        },
        GradientStop {
            pos: 32_897,
            color: [101, 101, 101, 200],
        },
    ];
    assert_eq!(
        sample_stops_16(&mid_stops, 32_768),
        [257 * 100 + 128, 257 * 100 + 128, 257 * 100 + 128, 257 * 200]
    );
    let mid_out = render_actions(
        &engine,
        zero_image(64, 64, PixelFormat::Rgba8),
        vec![grad_action(
            GradientKind::Linear,
            (-far, 0),
            (far, 0),
            mid_stops,
            100,
            SoftBlendMode::Normal,
            true,
            0,
        )],
    );
    let mid_bytes = read_image_bytes(&mid_out);
    let mut cnt100 = 0u32;
    let mut cnt101 = 0u32;
    for &px in mid_bytes.as_chunks::<4>().0 {
        // RGB 輝度相関：全画素 R == G == B
        assert_eq!(px[0], px[1], "色ノイズが出てはならない: {px:?}");
        assert_eq!(px[1], px[2], "色ノイズが出てはならない: {px:?}");
        assert_eq!(px[3], 200);
        if px[0] == 100 {
            cnt100 += 1;
        } else if px[0] == 101 {
            cnt101 += 1;
        } else {
            panic!("予期しない値: {px:?}");
        }
    }
    assert_eq!(
        (cnt100, cnt101),
        (2048, 2048),
        "正中間 v16 = 257*k + 128 で厳密 50.0% 無偏（2048/2048）"
    );

    // アルファ非ディザ：a16 が正中間 257*100 + 128 でも全 4096 画素で同一アルファ値（斑点なし）
    let alpha_mid_stops = vec![
        GradientStop {
            pos: 32_640,
            color: [200, 200, 200, 100],
        },
        GradientStop {
            pos: 32_897,
            color: [200, 200, 200, 101],
        },
    ];
    assert_eq!(
        sample_stops_16(&alpha_mid_stops, 32_768)[3],
        257 * 100 + 128
    );
    let alpha_mid_out = read_image_bytes(&render_actions(
        &engine,
        zero_image(64, 64, PixelFormat::Rgba8),
        vec![grad_action(
            GradientKind::Linear,
            (-far, 0),
            (far, 0),
            alpha_mid_stops,
            100,
            SoftBlendMode::Normal,
            true,
            0,
        )],
    ));
    let first_alpha = alpha_mid_out[3];
    for &px in alpha_mid_out.as_chunks::<4>().0 {
        assert_eq!(px[3], first_alpha, "アルファは非ディザで全画素同一: {px:?}");
    }

    // 3. 浅いランプ [20 -> 24] / 256px でのバンディング抑制（列平均の連続線形近似誤差）
    let ramp_stops = vec![
        GradientStop {
            pos: 0,
            color: [20, 20, 20, 255],
        },
        GradientStop {
            pos: 65_535,
            color: [24, 24, 24, 255],
        },
    ];
    let dithered = read_image_bytes(&render_actions(
        &engine,
        zero_image(256, 64, PixelFormat::Rgba8),
        vec![grad_action(
            GradientKind::Linear,
            (128, 0),
            (255 * 256 + 128, 0),
            ramp_stops.clone(),
            100,
            SoftBlendMode::Normal,
            true,
            0,
        )],
    ));
    let undithered = read_image_bytes(&render_actions(
        &engine,
        zero_image(256, 64, PixelFormat::Rgba8),
        vec![grad_action(
            GradientKind::Linear,
            (128, 0),
            (255 * 256 + 128, 0),
            ramp_stops,
            100,
            SoftBlendMode::Normal,
            false,
            0,
        )],
    ));
    let mut max_err_dither = 0.0f64;
    let mut max_err_nodither = 0.0f64;
    for x in 0..256usize {
        let ideal = 20.0 + 4.0 * (x as f64) / 255.0;
        let mean_d: f64 = (0..64usize)
            .map(|y| f64::from(dithered[(y * 256 + x) * 4]))
            .sum::<f64>()
            / 64.0;
        let mean_u: f64 = (0..64usize)
            .map(|y| f64::from(undithered[(y * 256 + x) * 4]))
            .sum::<f64>()
            / 64.0;
        max_err_dither = kura_engine::math::max(max_err_dither, (mean_d - ideal).abs());
        max_err_nodither = kura_engine::math::max(max_err_nodither, (mean_u - ideal).abs());
    }
    assert!(
        max_err_dither < 0.15,
        "ディザありの列平均誤差が大きすぎます: {max_err_dither:.4}"
    );
    assert!(
        max_err_nodither > 0.45,
        "ディザなしでは量子化段差（~0.5 LSB）があるはず: {max_err_nodither:.4}"
    );
}

/// E77-5：全 9 画素形式・全 15 合成モード vs `layer.blend` v2 1 ビット一致・トリム `Frames` キャンバス座標。
#[test]
fn e77_5_all_9_formats_all_15_blend_modes_and_trimmed_frames() {
    let engine = Engine::new().unwrap();

    // 1. 全 8 非パレット形式で半透明ストップ含むグラデーションが動作すること
    let gray_stops = vec![
        GradientStop {
            pos: 0,
            color: [220, 220, 220, 255],
        },
        GradientStop {
            pos: 65_535,
            color: [40, 40, 40, 0],
        },
    ];
    let color_stops = vec![
        GradientStop {
            pos: 0,
            color: [240, 80, 40, 255],
        },
        GradientStop {
            pos: 65_535,
            color: [20, 120, 250, 0],
        },
    ];
    for fmt in [
        PixelFormat::Rgba8,
        PixelFormat::Rgba16,
        PixelFormat::Rgb8,
        PixelFormat::Rgb16,
        PixelFormat::Gray8,
        PixelFormat::Gray16,
        PixelFormat::GrayA8,
        PixelFormat::GrayA16,
    ] {
        let is_gray = matches!(
            fmt,
            PixelFormat::Gray8 | PixelFormat::Gray16 | PixelFormat::GrayA8 | PixelFormat::GrayA16
        );
        let input = InputGen::Noise {
            w: 16,
            h: 12,
            fmt,
            seed: 500 + fmt as u64,
        }
        .generate()
        .unwrap();
        let out = render_actions(
            &engine,
            input,
            vec![grad_action(
                GradientKind::Linear,
                fp(0, 0),
                fp(16, 12),
                if is_gray {
                    gray_stops.clone()
                } else {
                    color_stops.clone()
                },
                80,
                SoftBlendMode::Multiply,
                true,
                0,
            )],
        );
        assert_eq!(
            out.shape(),
            Shape::Image {
                w: Dim::Exact(16),
                h: Dim::Exact(12),
                fmt
            }
        );
    }

    // 2. Gray* で非灰色ストップは拒否、Indexed8 は推論拒否
    for fmt in [
        PixelFormat::Gray8,
        PixelFormat::Gray16,
        PixelFormat::GrayA8,
        PixelFormat::GrayA16,
    ] {
        let mut g = Graph::new_single();
        g.push_linear(
            Actions::ID,
            Actions::VERSION,
            serde_json::to_value(PaintParams {
                actions: ActionList::from(vec![grad_action(
                    GradientKind::Linear,
                    fp(0, 0),
                    fp(8, 8),
                    color_stops.clone(),
                    100,
                    SoftBlendMode::Normal,
                    true,
                    0,
                )]),
            })
            .unwrap(),
            0,
        )
        .unwrap();
        let mut shapes = BTreeMap::new();
        shapes.insert(
            InputId(0),
            Shape::Image {
                w: Dim::Exact(8),
                h: Dim::Exact(8),
                fmt,
            },
        );
        assert!(engine.compile(&g, &shapes).is_err(), "Gray 非灰色 {fmt:?}");
    }
    {
        let mut g = Graph::new_single();
        g.push_linear(
            Actions::ID,
            Actions::VERSION,
            serde_json::to_value(PaintParams {
                actions: ActionList::from(vec![grad_action(
                    GradientKind::Linear,
                    fp(0, 0),
                    fp(8, 8),
                    gray_stops.clone(),
                    100,
                    SoftBlendMode::Normal,
                    true,
                    0,
                )]),
            })
            .unwrap(),
            0,
        )
        .unwrap();
        let mut shapes = BTreeMap::new();
        shapes.insert(
            InputId(0),
            Shape::Image {
                w: Dim::Exact(8),
                h: Dim::Exact(8),
                fmt: PixelFormat::Indexed8,
            },
        );
        assert!(engine.compile(&g, &shapes).is_err(), "Indexed8 拒否");
    }

    // 3. 全 15 合成モードが layer.blend v2 と 1 ビット完全一致すること
    let base_img = InputGen::Noise {
        w: 16,
        h: 12,
        fmt: PixelFormat::Rgba8,
        seed: 701,
    }
    .generate()
    .unwrap();
    // まず透明キャンバスへ Normal・opacity=100 でグラデーションを描いた「前景画像」を作る
    let grad_layer = render_actions(
        &engine,
        zero_image(16, 12, PixelFormat::Rgba8),
        vec![grad_action(
            GradientKind::Linear,
            fp(0, 0),
            fp(16, 12),
            color_stops.clone(),
            100,
            SoftBlendMode::Normal,
            true,
            0,
        )],
    );
    for &mode in SoftBlendMode::ALL {
        let via_grad = render_actions(
            &engine,
            base_img.clone(),
            vec![grad_action(
                GradientKind::Linear,
                fp(0, 0),
                fp(16, 12),
                color_stops.clone(),
                100,
                mode,
                true,
                0,
            )],
        );
        // layer.blend v2 で base + grad_layer を同じ mode・opacity=1.0 で合成した結果と 1 ビット一致
        let g_blend = multi_node_graph(
            "layer.blend",
            2,
            json!({
                "mode": mode,
                "opacity": 1.0,
                "offset": { "x": 0, "y": 0 },
                "composite": "over"
            }),
            2,
        )
        .unwrap();
        let mut shapes = BTreeMap::new();
        shapes.insert(InputId(0), base_img.shape());
        shapes.insert(InputId(1), grad_layer.shape());
        let plan = engine.compile(&g_blend, &shapes).unwrap();
        let mut vals = BTreeMap::new();
        vals.insert(
            InputId(0),
            InputValue {
                value: base_img.clone(),
                source: Digest([1; 32]),
            },
        );
        vals.insert(
            InputId(1),
            InputValue {
                value: grad_layer.clone(),
                source: Digest([2; 32]),
            },
        );
        let via_blend = engine.render(&plan, &vals, &NoMonitor).unwrap().outputs[0]
            .value
            .clone();
        assert_eq!(
            read_image_bytes(&via_grad),
            read_image_bytes(&via_blend),
            "mode={mode:?} が layer.blend v2 と 1 ビット一致すること"
        );
    }

    // 4. トリム済み Frames（非ゼロ frame.offset）で、画素中心と BLUE_NOISE_64 の両方がキャンバス座標を使うこと
    let (cw, ch) = (96u32, 80u32);
    let (ox, oy, tw, th) = (17i64, 23i64, 31u32, 27u32);
    let full_grad = render_actions(
        &engine,
        zero_image(cw, ch, PixelFormat::Rgba8),
        vec![grad_action(
            GradientKind::Linear,
            fp(5, 7),
            fp(85, 70),
            color_stops.clone(),
            85,
            SoftBlendMode::Normal,
            true,
            0,
        )],
    );
    let Value::Image(full_img) = &full_grad else {
        panic!();
    };
    let mut expected_crop = vec![0u8; (tw * th * 4) as usize];
    full_img
        .px
        .read_rect(IRect::new(ox, oy, tw, th), &mut expected_crop)
        .unwrap();

    let frames = Value::Frames(Arc::new(
        Frames::new(
            vec![
                Frame {
                    px: Raster::zeroed(tw, th, PixelFormat::Rgba8, None).unwrap(),
                    offset: IPoint { x: 0, y: 0 },
                    duration_ms: 100,
                },
                Frame {
                    px: Raster::zeroed(tw, th, PixelFormat::Rgba8, None).unwrap(),
                    offset: IPoint { x: ox, y: oy },
                    duration_ms: 100,
                },
            ],
            Size { w: cw, h: ch },
            ImageMeta::default(),
            0,
        )
        .unwrap(),
    ));
    let framed_out = render_actions(
        &engine,
        frames,
        vec![grad_action(
            GradientKind::Linear,
            fp(5, 7),
            fp(85, 70),
            color_stops,
            85,
            SoftBlendMode::Normal,
            true,
            1,
        )],
    );
    let Value::Frames(out_fs) = &framed_out else {
        panic!();
    };
    let mut got_crop = vec![0u8; (tw * th * 4) as usize];
    out_fs.frames()[1]
        .px
        .read_rect(IRect::new(0, 0, tw, th), &mut got_crop)
        .unwrap();
    assert_eq!(
        got_crop, expected_crop,
        "トリム済みフレームのグラデーション（画素中心＋ブルーノイズ位相）がフルキャンバス切り出しと 1 ビット一致すること"
    );
    // 対象外のフレーム 0 は無変更のまま Tile::Zero
    assert_all_zero_tiles(&out_fs.frames()[0].px, "対象外フレーム 0");
    // BLUE_NOISE_64 参照確認（インポート使用）
    assert_eq!(BLUE_NOISE_64[0].len(), 64);
}

/// E77-6：E18（1/3/16 スレッド決定性）・E21（`apply == apply_appended`）・E25（`MAX_PAINT_WORK`・途中キャンセル）・E31（`render_view`）・E32（`plan_level(2)`）。
#[test]
fn e77_6_e18_e21_e25_e31_e32_multithread_appended_cancel_view_preview() {
    let input = InputGen::Noise {
        w: 520,
        h: 300,
        fmt: PixelFormat::Rgba8,
        seed: 777,
    }
    .generate()
    .unwrap();
    let stops = vec![
        GradientStop {
            pos: 0,
            color: [230, 60, 40, 255],
        },
        GradientStop {
            pos: 32_768,
            color: [30, 200, 140, 160],
        },
        GradientStop {
            pos: 65_535,
            color: [20, 40, 240, 0],
        },
    ];

    let engine = Engine::new().unwrap();

    // 1. E18：1 / 3 / 16 スレッド完全一致（Linear / Radial / Angular 全て）
    for kind in [
        GradientKind::Linear,
        GradientKind::Radial,
        GradientKind::Angular,
    ] {
        let act = grad_action(
            kind,
            fp(40, 30),
            fp(460, 260),
            stops.clone(),
            85,
            SoftBlendMode::Overlay,
            true,
            0,
        );
        let mut results = Vec::new();
        for threads in [1usize, 3, 16] {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap();
            let out = pool.install(|| render_actions(&engine, input.clone(), vec![act.clone()]));
            results.push(read_image_bytes(&out));
        }
        assert_eq!(results[0], results[1], "E18 1T vs 3T ({kind:?})");
        assert_eq!(results[0], results[2], "E18 1T vs 16T ({kind:?})");
    }

    // 2. E21：セッションの Edit::AppendItems（apply_appended）と最初から適用が 1 ビット完全一致
    let a0 = PaintAction::SoftStroke {
        tool: SoftTool::Brush,
        color: Some(PaintColor::Rgba([250, 220, 40, 220])),
        blend: SoftBlendMode::Normal,
        brush: SoftBrush {
            shape: BrushShape::Circle,
            size: 16,
            hardness: 50,
            spacing: 25,
        },
        flow: 75,
        opacity: 90,
        frame: 0,
        points: FixedPointList(vec![
            IPoint {
                x: 20 * FIXED_SCALE,
                y: 20 * FIXED_SCALE,
            },
            IPoint {
                x: 280 * FIXED_SCALE,
                y: 260 * FIXED_SCALE,
            },
        ]),
    };
    let a1 = grad_action(
        GradientKind::Linear,
        fp(0, 0),
        fp(520, 300),
        stops.clone(),
        70,
        SoftBlendMode::Multiply,
        true,
        0,
    );
    let a2 = grad_action(
        GradientKind::Radial,
        fp(260, 150),
        fp(420, 150),
        stops.clone(),
        60,
        SoftBlendMode::Screen,
        true,
        0,
    );

    let mut g0 = Graph::new_single();
    let paint_id = g0
        .push_linear(
            Actions::ID,
            Actions::VERSION,
            serde_json::to_value(PaintParams {
                actions: ActionList::from(vec![a0.clone()]),
            })
            .unwrap(),
            0,
        )
        .unwrap();
    let mut sess =
        EditSession::open(&engine, &g0, Digest([7; 32]), HistoryLimits::default()).unwrap();
    let mut cache = NodeCache::new(1 << 28);
    let mut inputs_fp = BTreeMap::new();
    inputs_fp.insert(
        InputId(0),
        FingerprintedInput::new(input.clone(), Digest([9; 32])).unwrap(),
    );
    let mut shapes = BTreeMap::new();
    shapes.insert(InputId(0), input.shape());

    let mut prev_plan = engine
        .compile_snapshot(sess.current(), &shapes, None)
        .unwrap();
    let _ = engine
        .render_cached(
            &prev_plan,
            &inputs_fp,
            &mut cache,
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap();

    // 追記 1: Linear Gradient、追記 2: Radial Gradient
    for added in [&a1, &a2] {
        sess.commit(
            &engine,
            Edit::AppendItems {
                node: paint_id,
                field: "actions".into(),
                items: vec![serde_json::to_value(added).unwrap()],
            },
            CommitMode::Step,
        )
        .unwrap();
        let p_inc = engine
            .compile_snapshot(sess.current(), &shapes, Some(&prev_plan))
            .unwrap();
        let out_inc = engine
            .render_cached(
                &p_inc,
                &inputs_fp,
                &mut cache,
                &RenderOptions::default(),
                &NoMonitor,
            )
            .unwrap()
            .outputs[0]
            .value
            .clone();
        let out_full = engine
            .render(
                &engine.compile(&sess.current().to_graph(), &shapes).unwrap(),
                &BTreeMap::from([(
                    InputId(0),
                    InputValue {
                        value: input.clone(),
                        source: Digest([9; 32]),
                    },
                )]),
                &NoMonitor,
            )
            .unwrap()
            .outputs[0]
            .value
            .clone();
        assert_eq!(
            read_image_bytes(&out_inc),
            read_image_bytes(&out_full),
            "E21 apply_appended == apply"
        );
        prev_plan = p_inc;
    }

    // 3. E31（render_view 部分表示）＆ E32（plan_level(2) プレビュー縮小継ぎ目）一致
    let full_val = engine
        .render_cached(
            &prev_plan,
            &inputs_fp,
            &mut cache,
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap()
        .outputs[0]
        .value
        .clone();
    let vp_rect = IRect::new(200, 100, 180, 140);
    let mut vp_rects = Rects::new();
    vp_rects.push(vp_rect);
    let view_req = ViewRequest {
        output: OutputId(0),
        area: Area::frame(0, vp_rects),
        focus: Some(NodeId(1)),
    };
    let view_out = engine
        .render_view(
            &prev_plan, &inputs_fp, &mut cache, &view_req, None, &NoMonitor,
        )
        .unwrap();
    let Value::Image(full_img) = &full_val else {
        panic!();
    };
    let Value::Image(view_img) = view_out.view.value().exact().unwrap() else {
        panic!();
    };
    let mut full_crop = vec![0u8; (vp_rect.w * vp_rect.h * 4) as usize];
    let mut view_crop = vec![0u8; (vp_rect.w * vp_rect.h * 4) as usize];
    full_img.px.read_rect(vp_rect, &mut full_crop).unwrap();
    view_img.px.read_rect(vp_rect, &mut view_crop).unwrap();
    assert_eq!(view_crop, full_crop, "E31 render_view == full crop");

    // E32: plan_level(2)（paint.actions v2 → adjust.exposure）
    sess.commit(
        &engine,
        Edit::AddNode {
            at: 1,
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.4 }),
            seed: None,
            extra_inputs: Vec::new(),
        },
        CommitMode::Step,
    )
    .unwrap();
    let p_exp = engine
        .compile_snapshot(sess.current(), &shapes, Some(&prev_plan))
        .unwrap();
    let lp2 = engine.plan_level(&p_exp, 2).unwrap();
    assert!(lp2.fallback.is_none());
    let mut cache_l2 = NodeCache::new(1 << 28);
    let out_l2 = engine
        .render_cached(
            &lp2.plan,
            &inputs_fp,
            &mut cache_l2,
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap()
        .outputs[0]
        .value
        .clone();
    let Value::Image(img_l2) = out_l2 else {
        panic!();
    };
    assert_eq!(img_l2.px.width(), 520 / 4);
    assert_eq!(img_l2.px.height(), 300 / 4);

    // 4. E25：MAX_PAINT_WORK 超過の事前 TooLarge 拒否と途中キャンセル
    //    4096x4096 (16,777,216 px) で 65 個のグラデーションは 65 * 2^24 = 1,090,519,040 > 2^30 (MAX_PAINT_WORK)
    let big_shape = Shape::Image {
        w: Dim::Exact(4096),
        h: Dim::Exact(4096),
        fmt: PixelFormat::Rgba8,
    };
    let over_count = (MAX_PAINT_WORK / (4096 * 4096) + 1) as usize;
    let too_many = vec![a1.clone(); over_count];
    let mut g_dos = Graph::new_single();
    g_dos
        .push_linear(
            Actions::ID,
            Actions::VERSION,
            serde_json::to_value(PaintParams {
                actions: ActionList::from(too_many),
            })
            .unwrap(),
            0,
        )
        .unwrap();
    let Err(issues) = engine.compile(&g_dos, &BTreeMap::from([(InputId(0), big_shape)])) else {
        panic!("MAX_PAINT_WORK 超過はエラーになるべき");
    };
    assert!(
        issues.0.iter().any(|i| i.code == IssueCode::TooLarge),
        "MAX_PAINT_WORK 超過は TooLarge: {issues:?}"
    );

    // 途中キャンセル（par_blocks 検査）
    struct CancelAfter(AtomicUsize, AtomicBool);
    impl Monitor for CancelAfter {
        fn canceled(&self) -> bool {
            let n = self.0.fetch_add(1, Ordering::Relaxed);
            if n >= 2 {
                self.1.store(true, Ordering::Relaxed);
            }
            self.1.load(Ordering::Relaxed)
        }
    }
    let cancel_mon = CancelAfter(AtomicUsize::new(0), AtomicBool::new(false));
    let big_input = zero_image(1024, 1024, PixelFormat::Rgba8);
    let mut g_big = Graph::new_single();
    g_big
        .push_linear(
            Actions::ID,
            Actions::VERSION,
            serde_json::to_value(PaintParams {
                actions: ActionList::from(vec![a1]),
            })
            .unwrap(),
            0,
        )
        .unwrap();
    let plan_big = engine
        .compile(&g_big, &BTreeMap::from([(InputId(0), big_input.shape())]))
        .unwrap();
    let res = engine.render(
        &plan_big,
        &BTreeMap::from([(
            InputId(0),
            InputValue {
                value: big_input,
                source: Digest([4; 32]),
            },
        )]),
        &cancel_mon,
    );
    assert!(
        matches!(res, Err(EngineError::Canceled)),
        "途中キャンセルは Canceled を返すべき: {res:?}"
    );

    // 5. Actions::work_bytes 見積もり：< 512x512 はタイル管理配列のみ、>= 512x512 は 512 KiB ストップ LUT を加算
    let check_work = |w: u64, h: u64, want: u64| {
        let params = PaintParams {
            actions: ActionList::from(vec![grad_action(
                GradientKind::Linear,
                fp(0, 0),
                fp(w as i64, 0),
                vec![
                    GradientStop {
                        pos: 0,
                        color: [0, 0, 0, 255],
                    },
                    GradientStop {
                        pos: 65_535,
                        color: [255, 255, 255, 255],
                    },
                ],
                100,
                SoftBlendMode::Normal,
                true,
                0,
            )]),
        };
        let shape = Shape::Image {
            w: Dim::Exact(w),
            h: Dim::Exact(h),
            fmt: PixelFormat::Rgba8,
        };
        assert_eq!(
            <Actions as kura_engine::op::Op>::work_bytes(&params, &[shape], &shape),
            kura_engine::op::Work::shared(want),
            "Actions::work_bytes {w}x{h}"
        );
        let tile_meta = w
            .div_ceil(256)
            .saturating_mul(h.div_ceil(256))
            .saturating_mul(64);
        if w * h < 512 * 512 {
            assert_eq!(want, tile_meta);
        } else {
            assert_eq!(want, tile_meta + 524_288);
        }
        let mut g_w = Graph::new_single();
        g_w.push_linear(
            Actions::ID,
            Actions::VERSION,
            serde_json::to_value(&params).unwrap(),
            0,
        )
        .unwrap();
        let plan_w = engine
            .compile(&g_w, &BTreeMap::from([(InputId(0), shape)]))
            .unwrap();
        let est = engine
            .estimate(
                &plan_w,
                &kura_engine::render::estimate::EstimateSpec::default(),
                None,
            )
            .unwrap();
        // 入力 (w*h*4) + 出力 (w*h*4) + work_bytes が見積もりピークへ確実に反映される
        assert!(
            est.peak >= w * h * 4 * 2 + want,
            "{w}x{h}: est.peak={} < expected {}",
            est.peak,
            w * h * 4 * 2 + want
        );
    };
    check_work(256, 256, 64);
    check_work(511, 512, 256);
    check_work(512, 512, 256 + 524_288);
    check_work(4096, 4096, 16_384 + 524_288);
}

/// 4096² RGBA8・3 スレッドの全面線形／円形／角度グラデーション実測（NFR-12 ≤ 25 ms 確認用）。
#[test]
#[ignore = "計測（--release -- --ignored --nocapture）"]
#[allow(clippy::disallowed_methods)]
fn bench_gradient_4096() {
    use std::time::Instant;
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(3)
        .build()
        .unwrap();
    let stops = vec![
        GradientStop {
            pos: 0,
            color: [20, 40, 220, 255],
        },
        GradientStop {
            pos: 32_768,
            color: [240, 180, 30, 255],
        },
        GradientStop {
            pos: 65_535,
            color: [10, 200, 110, 255],
        },
    ];
    let mut base =
        Raster::filled(4096, 4096, PixelFormat::Rgba8, None, &[30, 40, 50, 255]).unwrap();
    for kind in [
        GradientKind::Linear,
        GradientKind::Radial,
        GradientKind::Angular,
    ] {
        // ウォームアップ 2 回（スレッドプール起床・命令キャッシュ安定化）
        for _ in 0..2 {
            let mut r = base.clone();
            pool.install(|| {
                kura_engine::paint::gradient::apply_gradient(
                    &mut r,
                    IPoint { x: 0, y: 0 },
                    kind,
                    IPoint { x: 0, y: 0 },
                    IPoint {
                        x: 4096 * FIXED_SCALE,
                        y: 4096 * FIXED_SCALE,
                    },
                    &stops,
                    100,
                    SoftBlendMode::Normal,
                    true,
                    &NoMonitor,
                )
                .unwrap();
            });
        }
        let mut times = Vec::new();
        for _ in 0..15 {
            let mut r = base.clone();
            let t0 = Instant::now();
            pool.install(|| {
                kura_engine::paint::gradient::apply_gradient(
                    &mut r,
                    IPoint { x: 0, y: 0 },
                    kind,
                    IPoint { x: 0, y: 0 },
                    IPoint {
                        x: 4096 * FIXED_SCALE,
                        y: 4096 * FIXED_SCALE,
                    },
                    &stops,
                    100,
                    SoftBlendMode::Normal,
                    true,
                    &NoMonitor,
                )
                .unwrap();
            });
            times.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        times.sort_by(|a, b| a.total_cmp(b));
        let p50 = times[times.len() / 2];
        let p95 = times[(times.len() * 95) / 100];
        let max_ms = times[times.len() - 1];
        eprintln!(
            "gradient-4096 ({kind:?}, 3T, 3-stop dithered): p50={p50:.2} ms, p95={p95:.2} ms, max={max_ms:.2} ms"
        );
    }
    let _ = &mut base;
}
