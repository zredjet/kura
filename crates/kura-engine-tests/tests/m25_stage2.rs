//! M25 段 2 受け入れテスト E87（docs/editing.md §17 E87・§25.3）。
//!
//! - 図形 7 種（矩形・角丸矩形・楕円・多角形・星・線・矢印）＋開／閉 3 次ベジェパス・`nonZero`/`evenOdd`
//! - 塗り（なし／単色／線形グラデ／円形グラデ）および空図形 `1×1` 透明 `Tile::Zero` ガード
//! - ストローク配置 3 種（`center` / `inside` マスククリップ 0px はみ出し / `outside` `Clear`+`Plus`
//!   半透明塗り内部非透け＆不透明塗り境界シーム 0）・開パス `center` 扱い・矢印複合合成
//! - 破線（奇数長複製・オフセット・負オフセット・不正破線／過剰繰り返し拒否）・先端／角／マイター
//! - 0 長さ `line`/`arrow` 退化キャップ・短軸 `arrow` 比例クランプ・過剰ノード／過剰空サブパス拒否
//! - 純粋変換 `shape_to_vector_path` 全 7 種 1 ビット完全一致・`shape_bounds`
//! - `Preview::Scaled` レベル 0〜3・1/3/16 スレッド決定性・`work_bytes`・E15 中止・24MP レベル 2 予備実測

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use kura_engine::budget::{Class, MemoryBudget};
use kura_engine::doc::{
    DecodeOptions, Expand, FormatChoice, Graph, InputId, InputRole, InputSlot, Node, NodeId,
    OutputId, OutputSpec, PortRef, RULES, SCHEMA,
};
use kura_engine::monitor::{CancelFlag, NoMonitor};
use kura_engine::op::{Op, Work};
use kura_engine::ops::shape::render::{
    BezierNode, MAX_VECTOR_NODES, MAX_VECTOR_SUBPATHS, ShapeKind, ShapeRender, ShapeRenderParams,
    StrokeAlign, StrokeCap, VectorFillRule, VectorPath, VectorStroke, VectorSubpath, shape_bounds,
    shape_to_vector_path, validate_shape_kind,
};
use kura_engine::ops::vector::{GradientStop, StrokeJoin, VectorFill};
use kura_engine::render::Engine;
use kura_engine::render::cache::{FingerprintedInput, NodeCache, RenderOptions};
use kura_engine::render::estimate::EstimateSpec;
use kura_engine::render::preview::level_shape;
use kura_engine::shape::Shape;
use kura_engine::testgen::InputGen;
use kura_engine::value::{Raster, Value};
use kura_engine::{EngineError, IssueCode, Limits};
use serde_json::json;

fn shape_graph_raw(params: serde_json::Value) -> Graph {
    Graph {
        schema: SCHEMA,
        rules: RULES,
        inputs: vec![],
        nodes: vec![Node {
            id: NodeId(1),
            op: "shape.render".into(),
            v: 1,
            params,
            inputs: vec![],
            seed: 1,
            enabled: true,
            meta: None,
        }],
        outputs: vec![OutputSpec {
            id: OutputId(0),
            from: PortRef::Node { id: NodeId(1) },
            format: FormatChoice::Keep,
            quantize: None,
            expand: Expand::One,
        }],
        next_id: 2,
        working_color_space: None,
    }
}

fn shape_graph(params: &ShapeRenderParams) -> Graph {
    shape_graph_raw(serde_json::to_value(params).unwrap())
}

fn render_shape_with(engine: &Engine, params: &ShapeRenderParams) -> Value {
    let g = shape_graph(params);
    let plan = engine.compile(&g, &BTreeMap::new()).unwrap();
    let out = engine
        .render(&plan, &BTreeMap::new(), &NoMonitor)
        .unwrap()
        .outputs
        .remove(0)
        .value;
    assert!(
        plan.output_shapes()[0].1.admits(&out.shape()),
        "E9: 出力形 {:?} が推論形 {:?} に適合すること",
        out.shape(),
        plan.output_shapes()[0].1
    );
    out
}

fn render_shape(params: &ShapeRenderParams) -> Value {
    let engine = Engine::new().unwrap();
    render_shape_with(&engine, params)
}

fn render_raster(params: &ShapeRenderParams) -> Raster {
    let v = render_shape(params);
    raster_of(&v).clone()
}

fn raster_of(v: &Value) -> &Raster {
    let Value::Image(img) = v else {
        panic!("expected Image, got {:?}", v.kind());
    };
    &img.px
}

fn non_transparent_count(px: &Raster) -> usize {
    px.to_rows()
        .unwrap()
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[3] > 0)
        .count()
}

fn pixel_at(px: &Raster, x: u32, y: u32) -> [u8; 4] {
    let w = px.width() as usize;
    let rows = px.to_rows().unwrap();
    let off = (y as usize * w + x as usize) * 4;
    [rows[off], rows[off + 1], rows[off + 2], rows[off + 3]]
}

fn solid_stroke(color: [u8; 4], width: f64, align: StrokeAlign) -> VectorStroke {
    VectorStroke {
        color,
        width,
        align,
        cap: StrokeCap::Butt,
        join: StrokeJoin::Round,
        miter_limit: 4.0,
        dash: vec![],
        dash_offset: 0.0,
    }
}

fn corner(x: f64, y: f64) -> BezierNode {
    BezierNode {
        anchor: [x, y],
        handle_in: None,
        handle_out: None,
    }
}

/// E87-1：図形 7 種すべてと開／閉 3 次ベジェパス・`nonZero`/`evenOdd` 塗り規則。
#[test]
fn e87_1_all_seven_primitives_and_bezier_paths_fill_rules() {
    let primitives = vec![
        ShapeKind::Rect {
            width: 120.0,
            height: 80.0,
        },
        ShapeKind::RoundedRect {
            width: 120.0,
            height: 80.0,
            radius: 20.0,
        },
        // radius > min(w, h)/2 クランプ（ピル形・正円形）
        ShapeKind::RoundedRect {
            width: 120.0,
            height: 60.0,
            radius: 999.0,
        },
        ShapeKind::RoundedRect {
            width: 80.0,
            height: 80.0,
            radius: 40.0,
        },
        ShapeKind::Ellipse {
            width: 110.0,
            height: 70.0,
        },
        ShapeKind::Polygon {
            width: 100.0,
            height: 100.0,
            sides: 5,
            rotation_deg: 22.5,
        },
        ShapeKind::Star {
            width: 110.0,
            height: 110.0,
            points: 7,
            inner_ratio: 0.4,
            rotation_deg: -15.0,
        },
        ShapeKind::Line {
            x1: 5.0,
            y1: 10.0,
            x2: 95.0,
            y2: 60.0,
        },
        ShapeKind::Arrow {
            x1: 10.0,
            y1: 40.0,
            x2: 110.0,
            y2: 40.0,
            head_length: 20.0,
            head_width: 18.0,
            start_head: false,
            end_head: true,
        },
        ShapeKind::Arrow {
            x1: 10.0,
            y1: 40.0,
            x2: 110.0,
            y2: 40.0,
            head_length: 20.0,
            head_width: 18.0,
            start_head: true,
            end_head: true,
        },
    ];

    for kind in primitives {
        let p = ShapeRenderParams {
            shape: kind.clone(),
            fill: VectorFill::Solid {
                color: [90, 180, 240, 255],
            },
            stroke: Some(solid_stroke([20, 30, 40, 255], 4.0, StrokeAlign::Center)),
            scale_level: 0,
        };
        let b = shape_bounds(&p).unwrap();
        assert!(!b.empty, "非空図形は empty=false: {kind:?}");
        let v = render_shape(&p);
        let r = raster_of(&v);
        assert_eq!((r.width(), r.height()), (b.width, b.height));
        assert!(
            non_transparent_count(r) > 50,
            "図形が可視描画されること: {kind:?}"
        );
    }

    // 2 重同心正方形（同じ時計回り向き）で NonZero と EvenOdd の中央穴あきを厳密検証
    let outer = VectorSubpath {
        closed: true,
        nodes: vec![
            corner(0.0, 0.0),
            corner(100.0, 0.0),
            corner(100.0, 100.0),
            corner(0.0, 100.0),
        ],
    };
    let inner = VectorSubpath {
        closed: true,
        nodes: vec![
            corner(30.0, 30.0),
            corner(70.0, 30.0),
            corner(70.0, 70.0),
            corner(30.0, 70.0),
        ],
    };
    let p_nz = ShapeRenderParams {
        shape: ShapeKind::Path {
            path: VectorPath {
                subpaths: vec![outer.clone(), inner.clone()],
                fill_rule: VectorFillRule::NonZero,
            },
        },
        fill: VectorFill::Solid {
            color: [200, 100, 50, 255],
        },
        stroke: None,
        scale_level: 0,
    };
    let p_eo = ShapeRenderParams {
        shape: ShapeKind::Path {
            path: VectorPath {
                subpaths: vec![outer, inner],
                fill_rule: VectorFillRule::EvenOdd,
            },
        },
        ..p_nz.clone()
    };
    let r_nz = render_raster(&p_nz);
    let r_eo = render_raster(&p_eo);
    // origin = (-1, -1) なのでレイアウト (50, 50) は画素 (51, 51)
    assert_eq!(pixel_at(&r_nz, 51, 51), [200, 100, 50, 255]);
    assert_eq!(pixel_at(&r_eo, 51, 51), [0, 0, 0, 0]);
    // 外枠リング上の (15, 50) -> 画素 (16, 51) は両方塗りつぶし
    assert_eq!(pixel_at(&r_nz, 16, 51), [200, 100, 50, 255]);
    assert_eq!(pixel_at(&r_eo, 16, 51), [200, 100, 50, 255]);

    // 開いた 3 点ベジェ曲線：塗りがあっても弦を勝手に塗らず、線のみ描くこと
    let open_curve = ShapeKind::Path {
        path: VectorPath {
            subpaths: vec![VectorSubpath {
                closed: false,
                nodes: vec![
                    BezierNode {
                        anchor: [0.0, 0.0],
                        handle_in: None,
                        handle_out: Some([30.0, 80.0]),
                    },
                    BezierNode {
                        anchor: [100.0, 0.0],
                        handle_in: Some([-30.0, 80.0]),
                        handle_out: None,
                    },
                ],
            }],
            fill_rule: VectorFillRule::NonZero,
        },
    };
    let open_fill_only = ShapeRenderParams {
        shape: open_curve.clone(),
        fill: VectorFill::Solid {
            color: [255, 0, 0, 255],
        },
        stroke: None,
        scale_level: 0,
    };
    assert!(shape_bounds(&open_fill_only).unwrap().empty);
    let r_open_empty = render_raster(&open_fill_only);
    assert_eq!((r_open_empty.width(), r_open_empty.height()), (1, 1));
    assert_eq!(non_transparent_count(&r_open_empty), 0);

    let open_stroked = ShapeRenderParams {
        shape: open_curve,
        fill: VectorFill::Solid {
            color: [255, 0, 0, 255],
        },
        stroke: Some(solid_stroke([0, 255, 0, 255], 6.0, StrokeAlign::Center)),
        scale_level: 0,
    };
    let r_open_s = render_raster(&open_stroked);
    assert!(non_transparent_count(&r_open_s) > 100);
    // 塗りの赤画素は 1 画素も出ないこと
    for px in r_open_s.to_rows().unwrap().as_chunks::<4>().0 {
        assert_eq!(px[0], 0, "開パスは塗り色が出ないこと");
    }
}

/// E87-2：塗り 4 種（なし／単色／線形グラデ／円形グラデ）および空図形 `1×1` 透明 `Tile::Zero`。
#[test]
fn e87_2_fills_solid_linear_radial_and_empty_guard() {
    // 1) 塗りなし・線なし -> 1×1 完全透明 Tile::Zero
    let empty_cases = vec![
        ShapeRenderParams {
            shape: ShapeKind::Rect {
                width: 80.0,
                height: 60.0,
            },
            fill: VectorFill::None,
            stroke: None,
            scale_level: 0,
        },
        ShapeRenderParams {
            shape: ShapeKind::Rect {
                width: 80.0,
                height: 60.0,
            },
            fill: VectorFill::Solid {
                color: [255, 255, 255, 0],
            },
            stroke: Some(solid_stroke([255, 0, 0, 255], 0.0, StrokeAlign::Center)),
            scale_level: 0,
        },
        ShapeRenderParams {
            shape: ShapeKind::Path {
                path: VectorPath {
                    subpaths: vec![],
                    fill_rule: VectorFillRule::NonZero,
                },
            },
            fill: VectorFill::default(),
            stroke: Some(solid_stroke([255, 0, 0, 255], 4.0, StrokeAlign::Center)),
            scale_level: 0,
        },
        ShapeRenderParams {
            shape: ShapeKind::Line {
                x1: 0.0,
                y1: 0.0,
                x2: 100.0,
                y2: 0.0,
            },
            fill: VectorFill::default(),
            stroke: None,
            scale_level: 0,
        },
    ];
    for p in empty_cases {
        let b = shape_bounds(&p).unwrap();
        assert!(b.empty);
        assert_eq!((b.origin_x, b.origin_y, b.width, b.height), (0, 0, 1, 1));
        let v = render_shape(&p);
        let r = raster_of(&v);
        assert_eq!((r.width(), r.height()), (1, 1));
        assert!(r.is_zero_tile(0, 0), "空図形は Tile::Zero であること");
    }

    // 2) 線形グラデーション（左=赤、右=青）
    let lin = render_shape(&ShapeRenderParams {
        shape: ShapeKind::Rect {
            width: 100.0,
            height: 40.0,
        },
        fill: VectorFill::LinearGradient {
            start: [0.0, 0.5],
            end: [1.0, 0.5],
            stops: vec![
                GradientStop {
                    offset: 0.0,
                    color: [255, 0, 0, 255],
                },
                GradientStop {
                    offset: 1.0,
                    color: [0, 0, 255, 255],
                },
            ],
        },
        stroke: None,
        scale_level: 0,
    });
    let r_lin = raster_of(&lin);
    let left = pixel_at(r_lin, 4, 21);
    let right = pixel_at(r_lin, 97, 21);
    assert!(left[0] > 230 && left[2] < 25, "左端は赤: {left:?}");
    assert!(right[2] > 230 && right[0] < 25, "右端は青: {right:?}");

    // 3) 円形グラデーション（中央=白、外周=黒）
    let rad = render_shape(&ShapeRenderParams {
        shape: ShapeKind::Ellipse {
            width: 100.0,
            height: 100.0,
        },
        fill: VectorFill::RadialGradient {
            center: [0.5, 0.5],
            edge: [1.0, 0.5],
            stops: vec![
                GradientStop {
                    offset: 0.0,
                    color: [255, 255, 255, 255],
                },
                GradientStop {
                    offset: 1.0,
                    color: [0, 0, 0, 255],
                },
            ],
        },
        stroke: None,
        scale_level: 0,
    });
    let r_rad = raster_of(&rad);
    let center = pixel_at(r_rad, 51, 51);
    let rim = pixel_at(r_rad, 96, 51);
    assert!(center[0] > 235 && center[3] == 255, "中央は白: {center:?}");
    assert!(rim[0] < 40 && rim[3] == 255, "外周は暗: {rim:?}");
}

/// E87-3：ストローク配置 3 種（`center` / `inside` 0px はみ出し / `outside` 半透明塗り内部非透け＆
/// 不透明塗り曲線境界シーム 0）・開パス `center` 扱い・矢印 `outside` 複合合成。
#[test]
fn e87_3_stroke_alignments_center_inside_outside_knockout_and_no_seam() {
    // 1) inside：塗りだけの矩形と外接矩形が 1px も変わらず、外へはみ出さない
    let rect_fill_only = ShapeRenderParams {
        shape: ShapeKind::Rect {
            width: 100.0,
            height: 100.0,
        },
        fill: VectorFill::Solid {
            color: [0, 200, 0, 255],
        },
        stroke: None,
        scale_level: 0,
    };
    let rect_inside = ShapeRenderParams {
        stroke: Some(solid_stroke([255, 0, 0, 255], 10.0, StrokeAlign::Inside)),
        ..rect_fill_only.clone()
    };
    assert_eq!(
        shape_bounds(&rect_inside).unwrap(),
        shape_bounds(&rect_fill_only).unwrap(),
        "inside ストロークは外へ 0 px はみ出し"
    );
    let r_in = render_raster(&rect_inside);
    // 余白枠 (x=0, y=50) は完全透明、内側 5px (x=5, y=50) は純赤、中央 (x=51, y=51) は純緑
    assert_eq!(pixel_at(&r_in, 0, 50), [0, 0, 0, 0]);
    assert_eq!(pixel_at(&r_in, 5, 50), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&r_in, 51, 51), [0, 200, 0, 255]);

    // inside + fill=None でも閉パス内側のみ描画
    let r_in_nofill = render_raster(&ShapeRenderParams {
        fill: VectorFill::None,
        ..rect_inside.clone()
    });
    assert_eq!(pixel_at(&r_in_nofill, 0, 50), [0, 0, 0, 0]);
    assert_eq!(pixel_at(&r_in_nofill, 5, 50), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&r_in_nofill, 51, 51), [0, 0, 0, 0]);

    // 2) outside × 半透明塗り（楕円）：本体内部へストローク赤が 1 画素も透けないこと
    let ellipse_semi_out = ShapeRenderParams {
        shape: ShapeKind::Ellipse {
            width: 120.0,
            height: 120.0,
        },
        fill: VectorFill::Solid {
            color: [0, 200, 0, 100],
        },
        stroke: Some(solid_stroke([255, 0, 0, 255], 10.0, StrokeAlign::Outside)),
        scale_level: 0,
    };
    let r_semi = render_raster(&ellipse_semi_out);
    let mut pure_green_inside = 0usize;
    let mut pure_red_outside = 0usize;
    let mut leaked_red_inside = 0usize;
    for px in r_semi.to_rows().unwrap().as_chunks::<4>().0 {
        if px[3] == 100 && px[0] == 0 && (198..=201).contains(&px[1]) && px[2] == 0 {
            pure_green_inside += 1;
        } else if px[3] == 255 && px[0] == 255 && px[1] == 0 && px[2] == 0 {
            pure_red_outside += 1;
        } else if px[3] == 255 && px[0] > 40 && px[1] > 40 {
            leaked_red_inside += 1;
        }
    }
    assert!(
        pure_green_inside > 5000,
        "内部半透明緑: {pure_green_inside}"
    );
    assert!(pure_red_outside > 2000, "外側赤リング: {pure_red_outside}");
    assert_eq!(
        leaked_red_inside, 0,
        "半透明塗り内部へ不透明赤が透けないこと（Clear 抜き確認）"
    );

    // 3) outside × 不透明塗り（楕円曲線境界）：Clear + Plus で曲線境界の 1px シーム（α 落ち込み）が 0 であること
    let ellipse_opaque_out = ShapeRenderParams {
        shape: ShapeKind::Ellipse {
            width: 120.0,
            height: 120.0,
        },
        fill: VectorFill::Solid {
            color: [0, 200, 0, 255],
        },
        stroke: Some(solid_stroke([255, 0, 0, 255], 10.0, StrokeAlign::Outside)),
        scale_level: 0,
    };
    let b_opq = shape_bounds(&ellipse_opaque_out).unwrap();
    let r_opq = render_raster(&ellipse_opaque_out);
    let cx = 60.0 - b_opq.origin_x as f64;
    let cy = 60.0 - b_opq.origin_y as f64;
    // 境界半径 r = 60 付近（r ∈ [55, 65]）の全画素が α >= 254（シームなし）であること
    let mut seam_drops = 0usize;
    let mut boundary_checked = 0usize;
    for y in 0..r_opq.height() {
        for x in 0..r_opq.width() {
            let dx = x as f64 + 0.5 - cx;
            let dy = y as f64 + 0.5 - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            if (55.0..=65.0).contains(&dist) {
                boundary_checked += 1;
                let a = pixel_at(&r_opq, x, y)[3];
                if a < 254 {
                    seam_drops += 1;
                }
            }
        }
    }
    assert!(boundary_checked > 1000);
    assert_eq!(
        seam_drops, 0,
        "不透明塗り × outside ストローク曲線境界に α 欠けシームがないこと"
    );

    // 4) outside × fill=None：内部は完全透明、外側のみストローク
    let r_out_nofill = render_raster(&ShapeRenderParams {
        fill: VectorFill::None,
        ..ellipse_opaque_out.clone()
    });
    assert_eq!(
        pixel_at(&r_out_nofill, cx as u32, cy as u32),
        [0, 0, 0, 0],
        "outside + 塗りなしの中央は透明"
    );
    assert!(non_transparent_count(&r_out_nofill) > 2000);

    // 5) 開パス（Line）は Inside / Outside 指定でも Center と 1 ビット完全一致
    let line_center = ShapeRenderParams {
        shape: ShapeKind::Line {
            x1: 10.0,
            y1: 10.0,
            x2: 90.0,
            y2: 50.0,
        },
        fill: VectorFill::None,
        stroke: Some(solid_stroke([255, 255, 255, 255], 8.0, StrokeAlign::Center)),
        scale_level: 0,
    };
    let d_center = render_shape(&line_center).digest().unwrap();
    for align in [StrokeAlign::Inside, StrokeAlign::Outside] {
        let mut p = line_center.clone();
        p.stroke.as_mut().unwrap().align = align;
        assert_eq!(
            render_shape(&p).digest().unwrap(),
            d_center,
            "開パスは {align:?} でも center と一致"
        );
    }

    // 6) 複合図形（Arrow：開軸線＋閉鏃）× outside ストローク × 半透明塗り
    let arrow_out = ShapeRenderParams {
        shape: ShapeKind::Arrow {
            x1: 10.0,
            y1: 50.0,
            x2: 140.0,
            y2: 50.0,
            head_length: 30.0,
            head_width: 30.0,
            start_head: false,
            end_head: true,
        },
        fill: VectorFill::Solid {
            color: [0, 200, 0, 100],
        },
        stroke: Some(solid_stroke([255, 0, 0, 255], 6.0, StrokeAlign::Outside)),
        scale_level: 0,
    };
    let r_arr = render_raster(&arrow_out);
    let b_arr = shape_bounds(&arrow_out).unwrap();
    // 鏃内部（x=122, y=50）は純半透明緑（赤透けなし）、軸線中央（x=50, y=50）は純赤
    let head_px = pixel_at(
        &r_arr,
        (122 - b_arr.origin_x) as u32,
        (50 - b_arr.origin_y) as u32,
    );
    let shaft_px = pixel_at(
        &r_arr,
        (50 - b_arr.origin_x) as u32,
        (50 - b_arr.origin_y) as u32,
    );
    assert_eq!(head_px[0], 0, "矢印鏃内部に赤が透けないこと: {head_px:?}");
    assert_eq!(head_px[3], 100, "矢印鏃内部のアルファ維持: {head_px:?}");
    assert_eq!(shaft_px, [255, 0, 0, 255], "矢印軸線が描画されること");
}

/// E87-4：破線（奇数長複製・正負オフセット）・先端／角／マイター・引数バリデーション。
#[test]
fn e87_4_dashes_caps_joins_miter_and_validation() {
    let base_line = ShapeKind::Line {
        x1: 0.0,
        y1: 20.0,
        x2: 200.0,
        y2: 20.0,
    };
    // 奇数長破線 [12, 4, 6] と明示複製 [12, 4, 6, 12, 4, 6] が 1 ビット完全一致
    let p_odd = ShapeRenderParams {
        shape: base_line.clone(),
        fill: VectorFill::None,
        stroke: Some(VectorStroke {
            color: [255, 255, 255, 255],
            width: 6.0,
            align: StrokeAlign::Center,
            cap: StrokeCap::Butt,
            join: StrokeJoin::Round,
            miter_limit: 4.0,
            dash: vec![12.0, 4.0, 6.0],
            dash_offset: 0.0,
        }),
        scale_level: 0,
    };
    let mut p_even = p_odd.clone();
    p_even.stroke.as_mut().unwrap().dash = vec![12.0, 4.0, 6.0, 12.0, 4.0, 6.0];
    assert_eq!(
        render_shape(&p_odd).digest().unwrap(),
        render_shape(&p_even).digest().unwrap(),
        "奇数長破線の 2 倍複製が 1 ビット一致"
    );

    // dashOffset の位相移動および負オフセット（-4.0 == period(44.0) - 4.0 == 40.0）
    let mut p_off_neg = p_odd.clone();
    p_off_neg.stroke.as_mut().unwrap().dash_offset = -4.0;
    let mut p_off_pos = p_odd.clone();
    p_off_pos.stroke.as_mut().unwrap().dash_offset = 40.0;
    let d_off0 = render_shape(&p_odd).digest().unwrap();
    let d_off_neg = render_shape(&p_off_neg).digest().unwrap();
    let d_off_pos = render_shape(&p_off_pos).digest().unwrap();
    assert_ne!(d_off0, d_off_neg);
    assert_eq!(d_off_neg, d_off_pos, "負の dashOffset が周期法で正規化一致");

    // Cap 3 種（Butt < Round / Square で描画画素数・幅が変わる）
    let cap_counts: Vec<usize> = [StrokeCap::Butt, StrokeCap::Round, StrokeCap::Square]
        .into_iter()
        .map(|cap| {
            let p = ShapeRenderParams {
                shape: base_line.clone(),
                fill: VectorFill::None,
                stroke: Some(VectorStroke {
                    cap,
                    ..solid_stroke([255, 255, 255, 255], 16.0, StrokeAlign::Center)
                }),
                scale_level: 0,
            };
            non_transparent_count(raster_of(&render_shape(&p)))
        })
        .collect();
    assert!(
        cap_counts[0] < cap_counts[1] && cap_counts[1] < cap_counts[2],
        "Butt < Round < Square 画素数: {cap_counts:?}"
    );

    // Join 3 種（鋭角な星で Miter > Round > Bevel かつ Rect + miterLimit=100 で過剰膨張しない）
    let sharp_star = ShapeKind::Star {
        width: 120.0,
        height: 120.0,
        points: 5,
        inner_ratio: 0.2,
        rotation_deg: 0.0,
    };
    let star_miter = ShapeRenderParams {
        shape: sharp_star.clone(),
        fill: VectorFill::None,
        stroke: Some(VectorStroke {
            join: StrokeJoin::Miter,
            miter_limit: 12.0,
            ..solid_stroke([255, 255, 255, 255], 12.0, StrokeAlign::Center)
        }),
        scale_level: 0,
    };
    let star_bevel = ShapeRenderParams {
        stroke: Some(VectorStroke {
            join: StrokeJoin::Bevel,
            ..star_miter.stroke.clone().unwrap()
        }),
        ..star_miter.clone()
    };
    let bm = shape_bounds(&star_miter).unwrap();
    let bb = shape_bounds(&star_bevel).unwrap();
    assert!(
        bm.width > bb.width || bm.height > bb.height,
        "鋭角星の Miter は Bevel より外接矩形が広い: miter={bm:?}, bevel={bb:?}"
    );
    let _ = render_shape(&star_miter);

    // 90° 矩形 × miterLimit = 100 でも path.stroke 実外接矩形のため偽 TooLarge を起こさない
    let rect_miter100 = ShapeRenderParams {
        shape: ShapeKind::Rect {
            width: 100.0,
            height: 100.0,
        },
        fill: VectorFill::default(),
        stroke: Some(VectorStroke {
            join: StrokeJoin::Miter,
            miter_limit: 100.0,
            ..solid_stroke([0, 0, 0, 255], 20.0, StrokeAlign::Outside)
        }),
        scale_level: 0,
    };
    let b_rm = shape_bounds(&rect_miter100).unwrap();
    assert!(
        b_rm.width <= 150 && b_rm.height <= 150,
        "90° 矩形 miterLimit=100 は過膨張しない: {b_rm:?}"
    );
    let _ = render_shape(&rect_miter100);

    // 不正引数の拒否検証
    let engine = Engine::new().unwrap();
    let expect_reject = |raw: serde_json::Value, code: IssueCode, label: &str| {
        let g = shape_graph_raw(raw);
        let issues = engine
            .compile(&g, &BTreeMap::new())
            .err()
            .unwrap_or_else(|| panic!("{label}: 拒否されるべき"));
        assert!(
            issues.0.iter().any(|i| i.code == code),
            "{label}: 期待 {code:?}, 実際 {issues:?}"
        );
    };

    expect_reject(
        json!({ "shape": { "kind": "polygon", "width": 50, "height": 50, "sides": 2 } }),
        IssueCode::OutOfRange,
        "sides=2",
    );
    expect_reject(
        json!({ "shape": { "kind": "polygon", "width": 50, "height": 50, "sides": 65 } }),
        IssueCode::OutOfRange,
        "sides=65",
    );
    expect_reject(
        json!({ "shape": { "kind": "star", "width": 50, "height": 50, "points": 5, "innerRatio": 0.04 } }),
        IssueCode::OutOfRange,
        "innerRatio=0.04",
    );
    expect_reject(
        json!({ "shape": { "kind": "arrow", "x1": 0, "y1": 0, "x2": 50, "y2": 0, "headLength": 1.0, "headWidth": 10.0 } }),
        IssueCode::OutOfRange,
        "headLength=1",
    );
    expect_reject(
        json!({ "stroke": { "color": [0, 0, 0, 255], "width": 501.0 } }),
        IssueCode::OutOfRange,
        "stroke.width=501",
    );
    expect_reject(
        json!({ "stroke": { "color": [0, 0, 0, 255], "width": 4.0, "dash": [0.0, 0.0] } }),
        IssueCode::OutOfRange,
        "zero-sum dash",
    );
    expect_reject(
        json!({ "stroke": { "color": [0, 0, 0, 255], "width": 4.0, "dash": [0.0001, 0.0001] } }),
        IssueCode::OutOfRange,
        "tiny-sum dash",
    );
    expect_reject(
        json!({ "stroke": { "color": [0, 0, 0, 255], "width": 4.0, "dash": [-1.0, 4.0] } }),
        IssueCode::OutOfRange,
        "negative dash",
    );
    expect_reject(
        json!({ "stroke": { "color": [0, 0, 0, 255], "width": 4.0, "dash": [1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1] } }),
        IssueCode::OutOfRange,
        "17-elem dash",
    );
    expect_reject(
        json!({ "stroke": { "color": [0, 0, 0, 255], "width": 4.0, "dashOffset": 10001.0 } }),
        IssueCode::OutOfRange,
        "dashOffset=10001",
    );
    expect_reject(
        json!({ "fill": { "kind": "none", "extra": 1 } }),
        IssueCode::BadParams,
        "VectorFill::None unknown field",
    );
    // 巨大パス × 極小破線（繰り返し回数上限超過）
    expect_reject(
        json!({
            "shape": { "kind": "rect", "width": 20000.0, "height": 20000.0 },
            "stroke": { "color": [0, 0, 0, 255], "width": 2.0, "dash": [0.1, 0.1] }
        }),
        IssueCode::TooLarge,
        "excessive dash cycles",
    );
}

/// E87-5：0 長さ `line`/`arrow` 退化キャップ・短軸 `arrow` 比例クランプ・過剰ノード／過剰空サブパス拒否。
#[test]
fn e87_5_zero_length_line_arrow_short_shaft_and_dos_limits() {
    let zero_line = ShapeKind::Line {
        x1: 50.0,
        y1: 50.0,
        x2: 50.0,
        y2: 50.0,
    };
    let zero_arrow = ShapeKind::Arrow {
        x1: 50.0,
        y1: 50.0,
        x2: 50.0,
        y2: 50.0,
        head_length: 30.0,
        head_width: 24.0,
        start_head: true,
        end_head: true,
    };

    // Butt は空図形 1×1 Tile::Zero
    for kind in [zero_line.clone(), zero_arrow.clone()] {
        let p = ShapeRenderParams {
            shape: kind,
            fill: VectorFill::None,
            stroke: Some(VectorStroke {
                cap: StrokeCap::Butt,
                ..solid_stroke([255, 255, 255, 255], 20.0, StrokeAlign::Center)
            }),
            scale_level: 0,
        };
        assert!(shape_bounds(&p).unwrap().empty);
        assert!(render_raster(&p).is_zero_tile(0, 0));
    }

    // Round / Square は決定的退化キャップを描き、0 長さ Arrow が 0 長さ Line と 1 ビット一致
    let round_line = render_shape(&ShapeRenderParams {
        shape: zero_line.clone(),
        fill: VectorFill::None,
        stroke: Some(VectorStroke {
            cap: StrokeCap::Round,
            ..solid_stroke([255, 100, 50, 255], 20.0, StrokeAlign::Center)
        }),
        scale_level: 0,
    });
    let round_arrow = render_shape(&ShapeRenderParams {
        shape: zero_arrow.clone(),
        fill: VectorFill::None,
        stroke: Some(VectorStroke {
            cap: StrokeCap::Round,
            ..solid_stroke([255, 100, 50, 255], 20.0, StrokeAlign::Center)
        }),
        scale_level: 0,
    });
    assert_eq!(
        round_line.digest().unwrap(),
        round_arrow.digest().unwrap(),
        "0 長さ Arrow(Round) は Line(Round) と 1 ビット一致"
    );
    let square_line = render_shape(&ShapeRenderParams {
        shape: zero_line,
        fill: VectorFill::None,
        stroke: Some(VectorStroke {
            cap: StrokeCap::Square,
            ..solid_stroke([255, 100, 50, 255], 20.0, StrokeAlign::Center)
        }),
        scale_level: 0,
    });
    let square_arrow = render_shape(&ShapeRenderParams {
        shape: zero_arrow,
        fill: VectorFill::None,
        stroke: Some(VectorStroke {
            cap: StrokeCap::Square,
            ..solid_stroke([255, 100, 50, 255], 20.0, StrokeAlign::Center)
        }),
        scale_level: 0,
    });
    assert_eq!(
        square_line.digest().unwrap(),
        square_arrow.digest().unwrap(),
        "0 長さ Arrow(Square) は Line(Square) と 1 ビット一致"
    );
    let c_round = non_transparent_count(raster_of(&round_line));
    let c_square = non_transparent_count(raster_of(&square_line));
    assert!(
        c_round > 250 && c_square > c_round,
        "20px 退化円({c_round}) < 20px 退化正方形({c_square})"
    );

    // 短軸 Arrow（len=10 < startHead(40) + endHead(40)）：比例クランプで軸反転・NaN なし
    let short_double = ShapeKind::Arrow {
        x1: 20.0,
        y1: 50.0,
        x2: 30.0,
        y2: 50.0,
        head_length: 40.0,
        head_width: 24.0,
        start_head: true,
        end_head: true,
    };
    let vp_short = shape_to_vector_path(&short_double);
    // 軸線は長さ 0 で省略され、閉じた鏃 2 個だけ（全頂点 X ∈ [20, 30] に収まる）
    assert_eq!(vp_short.subpaths.len(), 2);
    for sp in &vp_short.subpaths {
        assert!(sp.closed);
        for n in &sp.nodes {
            assert!(n.anchor[0].is_finite() && n.anchor[1].is_finite());
            assert!(
                (20.0 - 1e-6..=30.0 + 1e-6).contains(&n.anchor[0]),
                "短軸クランプ後に軸外へ反転していないこと: {:?}",
                n.anchor
            );
        }
    }
    let _ = render_shape(&ShapeRenderParams {
        shape: short_double,
        fill: VectorFill::default(),
        stroke: Some(solid_stroke([0, 0, 0, 255], 2.0, StrokeAlign::Center)),
        scale_level: 0,
    });

    // 過剰ノード（16,385）および過剰空サブパス（4,097）は事前拒否
    let engine = Engine::new().unwrap();
    let too_many_nodes = ShapeRenderParams {
        shape: ShapeKind::Path {
            path: VectorPath {
                subpaths: vec![VectorSubpath {
                    closed: false,
                    nodes: vec![corner(1.0, 1.0); MAX_VECTOR_NODES + 1],
                }],
                fill_rule: VectorFillRule::NonZero,
            },
        },
        ..ShapeRenderParams::default()
    };
    let issues_nodes = engine
        .compile(&shape_graph(&too_many_nodes), &BTreeMap::new())
        .err()
        .expect("ノード上限超過は拒否");
    assert!(
        issues_nodes
            .0
            .iter()
            .any(|i| i.code == IssueCode::OutOfRange)
    );

    let too_many_empty_subpaths = ShapeRenderParams {
        shape: ShapeKind::Path {
            path: VectorPath {
                subpaths: vec![
                    VectorSubpath {
                        closed: false,
                        nodes: vec![],
                    };
                    MAX_VECTOR_SUBPATHS + 1
                ],
                fill_rule: VectorFillRule::NonZero,
            },
        },
        ..ShapeRenderParams::default()
    };
    let issues_sp = engine
        .compile(&shape_graph(&too_many_empty_subpaths), &BTreeMap::new())
        .err()
        .expect("空サブパス大量送り DoS は拒否");
    assert!(issues_sp.0.iter().any(|i| i.code == IssueCode::OutOfRange));
}

/// E87-6：純粋変換 `shape_to_vector_path` が全 7 プリミティブ（＋エッジケース）で外接矩形・画素 1 ビット完全一致。
#[test]
fn e87_6_shape_to_vector_path_matches_all_seven_primitives_bit_for_bit() {
    let cases = vec![
        ShapeKind::Rect {
            width: 130.0,
            height: 90.0,
        },
        ShapeKind::RoundedRect {
            width: 130.0,
            height: 90.0,
            radius: 0.0,
        },
        ShapeKind::RoundedRect {
            width: 130.0,
            height: 90.0,
            radius: 22.0,
        },
        ShapeKind::RoundedRect {
            width: 130.0,
            height: 60.0,
            radius: 30.0,
        },
        ShapeKind::RoundedRect {
            width: 80.0,
            height: 80.0,
            radius: 50.0,
        },
        ShapeKind::Ellipse {
            width: 140.0,
            height: 95.0,
        },
        ShapeKind::Polygon {
            width: 110.0,
            height: 110.0,
            sides: 6,
            rotation_deg: 30.0,
        },
        ShapeKind::Star {
            width: 120.0,
            height: 120.0,
            points: 5,
            inner_ratio: 0.38,
            rotation_deg: 12.0,
        },
        ShapeKind::Line {
            x1: 5.0,
            y1: 15.0,
            x2: 125.0,
            y2: 75.0,
        },
        ShapeKind::Line {
            x1: 40.0,
            y1: 40.0,
            x2: 40.0,
            y2: 40.0,
        },
        ShapeKind::Arrow {
            x1: 10.0,
            y1: 40.0,
            x2: 140.0,
            y2: 65.0,
            head_length: 22.0,
            head_width: 18.0,
            start_head: false,
            end_head: true,
        },
        ShapeKind::Arrow {
            x1: 10.0,
            y1: 40.0,
            x2: 140.0,
            y2: 65.0,
            head_length: 22.0,
            head_width: 18.0,
            start_head: true,
            end_head: true,
        },
        ShapeKind::Arrow {
            x1: 20.0,
            y1: 20.0,
            x2: 28.0,
            y2: 20.0,
            head_length: 30.0,
            head_width: 16.0,
            start_head: true,
            end_head: true,
        },
        ShapeKind::Arrow {
            x1: 30.0,
            y1: 30.0,
            x2: 30.0,
            y2: 30.0,
            head_length: 20.0,
            head_width: 16.0,
            start_head: true,
            end_head: true,
        },
    ];

    for kind in cases {
        let p_orig = ShapeRenderParams {
            shape: kind.clone(),
            fill: VectorFill::LinearGradient {
                start: [0.0, 0.0],
                end: [1.0, 1.0],
                stops: vec![
                    GradientStop {
                        offset: 0.0,
                        color: [100, 180, 255, 180],
                    },
                    GradientStop {
                        offset: 1.0,
                        color: [255, 120, 180, 180],
                    },
                ],
            },
            stroke: Some(VectorStroke {
                color: [30, 40, 50, 255],
                width: 6.0,
                align: StrokeAlign::Outside,
                cap: StrokeCap::Round,
                join: StrokeJoin::Round,
                miter_limit: 4.0,
                dash: vec![],
                dash_offset: 0.0,
            }),
            scale_level: 0,
        };
        let p_path = ShapeRenderParams {
            shape: ShapeKind::Path {
                path: shape_to_vector_path(&kind),
            },
            ..p_orig.clone()
        };
        assert_eq!(
            shape_bounds(&p_orig).unwrap(),
            shape_bounds(&p_path).unwrap(),
            "shape_to_vector_path の外接矩形一致: {kind:?}"
        );
        assert_eq!(
            render_shape(&p_orig).digest().unwrap(),
            render_shape(&p_path).digest().unwrap(),
            "shape_to_vector_path の画素ダイジェスト 1 ビット完全一致: {kind:?}"
        );
    }
}

/// E87-7：`Preview::Scaled`（レベル 0〜3）・1/3/16 スレッド決定性・`work_bytes`・E15 中止・等倍 `Limits` 対称性。
#[test]
fn e87_7_preview_scaled_multithread_determinism_work_bytes_and_cancel() {
    let engine = Engine::new().unwrap();
    let p = ShapeRenderParams {
        shape: ShapeKind::Star {
            width: 320.0,
            height: 240.0,
            points: 6,
            inner_ratio: 0.45,
            rotation_deg: 18.0,
        },
        fill: VectorFill::LinearGradient {
            start: [0.0, 0.0],
            end: [1.0, 1.0],
            stops: vec![
                GradientStop {
                    offset: 0.0,
                    color: [255, 160, 60, 200],
                },
                GradientStop {
                    offset: 1.0,
                    color: [80, 120, 255, 200],
                },
            ],
        },
        stroke: Some(VectorStroke {
            color: [20, 25, 35, 255],
            width: 8.0,
            align: StrokeAlign::Outside,
            cap: StrokeCap::Round,
            join: StrokeJoin::Round,
            miter_limit: 4.0,
            dash: vec![16.0, 8.0],
            dash_offset: 2.0,
        }),
        scale_level: 0,
    };

    let g = shape_graph(&p);
    let full_plan = engine.compile(&g, &BTreeMap::new()).unwrap();
    let full_shape = full_plan.output_shapes()[0].1;

    for lvl in 0..=3u8 {
        let lp = engine.plan_level(&full_plan, lvl).unwrap();
        assert_eq!(
            lp.plan.level(),
            lvl,
            "レベル {lvl} へフォールバックせず乗ること"
        );
        assert_eq!(
            lp.plan.output_shapes()[0].1,
            level_shape(&full_shape, lvl),
            "レベル {lvl} の推論形が level_shape と一致"
        );

        let mut rows_by_threads: Vec<Vec<u8>> = Vec::new();
        for threads in [1usize, 3, 16] {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap();
            let rows = pool.install(|| {
                let mut cache = NodeCache::new(64 << 20);
                let opts = RenderOptions {
                    digests: lp.plan.level() == 0,
                    ..RenderOptions::default()
                };
                let res = engine
                    .render_cached(&lp.plan, &BTreeMap::new(), &mut cache, &opts, &NoMonitor)
                    .unwrap();
                let v = &res.outputs[0].value;
                assert!(lp.plan.output_shapes()[0].1.admits(&v.shape()));
                raster_of(v).to_rows().unwrap()
            });
            rows_by_threads.push(rows);
        }
        assert_eq!(
            rows_by_threads[0], rows_by_threads[1],
            "1T == 3T (lvl {lvl})"
        );
        assert_eq!(
            rows_by_threads[0], rows_by_threads[2],
            "1T == 16T (lvl {lvl})"
        );
    }

    // work_bytes（共有パス＋256×256 タイル＋fill_path Path::clone 計上）：
    // 空=0, 低頂点非破線は shared 数 KiB・per_task は tile_buf + path_clone に収まること
    let out_shape = Shape::Image {
        w: kura_engine::Dim::Exact(100),
        h: kura_engine::Dim::Exact(100),
        fmt: kura_engine::value::PixelFormat::Rgba8,
    };
    let px_count = 10_000u64;
    let empty_p = ShapeRenderParams {
        fill: VectorFill::None,
        stroke: None,
        ..ShapeRenderParams::default()
    };
    assert_eq!(
        ShapeRender::work_bytes(&empty_p, &[], &out_shape),
        Work::ZERO
    );

    let center_p = ShapeRenderParams {
        stroke: Some(solid_stroke([0, 0, 0, 255], 4.0, StrokeAlign::Center)),
        ..ShapeRenderParams::default()
    };
    let w_center = ShapeRender::work_bytes(&center_p, &[], &out_shape);
    assert!(w_center.shared > 0 && w_center.shared < 16 * 1024);
    assert!(w_center.per_task > px_count * 4 && w_center.per_task < px_count * 4 + 8 * 1024);

    let inside_p = ShapeRenderParams {
        stroke: Some(solid_stroke([0, 0, 0, 255], 4.0, StrokeAlign::Inside)),
        ..ShapeRenderParams::default()
    };
    let w_inside = ShapeRender::work_bytes(&inside_p, &[], &out_shape);
    assert_eq!(w_inside.shared, w_center.shared);
    assert_eq!(w_inside.per_task - w_center.per_task, px_count);

    let outside_p = ShapeRenderParams {
        stroke: Some(solid_stroke([0, 0, 0, 255], 4.0, StrokeAlign::Outside)),
        ..ShapeRenderParams::default()
    };
    let w_outside = ShapeRender::work_bytes(&outside_p, &[], &out_shape);
    assert_eq!(w_outside.shared, w_center.shared);
    assert_eq!(w_outside.per_task - w_center.per_task, px_count * 4);

    // 大サイズ（1000×1000）でも 256×256 タイル 1 枚分（512 KiB）＋パス複製数 KiB に抑えられること
    let large_shape = Shape::Image {
        w: kura_engine::Dim::Exact(1000),
        h: kura_engine::Dim::Exact(1000),
        fmt: kura_engine::value::PixelFormat::Rgba8,
    };
    let w_large = ShapeRender::work_bytes(&outside_p, &[], &large_shape);
    assert!(w_large.shared < 16 * 1024);
    assert!(w_large.per_task >= 256 * 256 * 8 && w_large.per_task < 256 * 256 * 8 + 8 * 1024);

    let line_outside_p = ShapeRenderParams {
        shape: ShapeKind::Line {
            x1: 0.0,
            y1: 0.0,
            x2: 90.0,
            y2: 0.0,
        },
        fill: VectorFill::None,
        stroke: Some(solid_stroke([0, 0, 0, 255], 4.0, StrokeAlign::Outside)),
        scale_level: 0,
    };
    let w_line = ShapeRender::work_bytes(&line_outside_p, &[], &out_shape);
    assert!(w_line.shared > 0 && w_line.shared < 16 * 1024);
    assert!(w_line.per_task > px_count * 4 && w_line.per_task < px_count * 4 + 8 * 1024);

    // E15 中止
    let flag = CancelFlag::default();
    flag.cancel();
    assert!(matches!(
        engine.render(&full_plan, &BTreeMap::new(), &flag),
        Err(EngineError::Canceled)
    ));

    // 等倍 Limits 対称性：max_dim=100 で 200×120 は scaleLevel=0 でも scaleLevel=2 でも TooLarge 拒否
    let small_lim = Engine::with_limits(Limits {
        max_dim: 100,
        ..Limits::default()
    })
    .unwrap();
    for lvl in [0u8, 2] {
        let p_lvl = ShapeRenderParams {
            scale_level: lvl,
            ..ShapeRenderParams::default()
        };
        let issues = small_lim
            .compile(&shape_graph(&p_lvl), &BTreeMap::new())
            .err()
            .expect("等倍超過はレベルを問わず拒否されること");
        assert!(issues.0.iter().any(|i| i.code == IssueCode::TooLarge));
    }
}

/// E87-8（`#[ignore]`）：24MP（6000×4000）背景＋全面グラデーション角丸図形（外側ストローク付き）の
/// レベル 2（1500×1000）プレビュー 1 操作を 3 スレッド（`--release`）で計測し、p95 ≤ 25 ms を確認する。
#[test]
#[ignore]
#[allow(clippy::disallowed_methods)]
fn e87_8_bench_24mp_gradient_shape_preview_stage2() {
    let engine = Engine::new().unwrap();
    let bg = InputGen::Photo {
        w: 6000,
        h: 4000,
        seed: 2520,
    }
    .generate()
    .unwrap();

    let make_graph = |i: usize| -> Graph {
        let p = ShapeRenderParams {
            shape: ShapeKind::RoundedRect {
                width: 5900.0,
                height: 3900.0,
                radius: 120.0 + (i as f64) * 2.0,
            },
            fill: VectorFill::LinearGradient {
                start: [0.0, 0.0],
                end: [1.0, 1.0],
                stops: vec![
                    GradientStop {
                        offset: 0.0,
                        color: [255, 120, 80, 210],
                    },
                    GradientStop {
                        offset: 0.5,
                        color: [120, 90, 255, 190],
                    },
                    GradientStop {
                        offset: 1.0,
                        color: [40, 210, 240, 220],
                    },
                ],
            },
            stroke: Some(VectorStroke {
                color: [255, 255, 255, 255],
                width: 16.0,
                align: StrokeAlign::Outside,
                cap: StrokeCap::Round,
                join: StrokeJoin::Round,
                miter_limit: 4.0,
                dash: vec![],
                dash_offset: 0.0,
            }),
            scale_level: 0,
        };
        Graph {
            schema: SCHEMA,
            rules: RULES,
            inputs: vec![InputSlot {
                id: InputId(0),
                role: InputRole::Primary,
                decode: DecodeOptions::default(),
            }],
            nodes: vec![
                Node {
                    id: NodeId(1),
                    op: "shape.render".into(),
                    v: 1,
                    params: serde_json::to_value(&p).unwrap(),
                    inputs: vec![],
                    seed: 1,
                    enabled: true,
                    meta: None,
                },
                Node {
                    id: NodeId(2),
                    op: "layer.blend".into(),
                    v: 2,
                    params: json!({
                        "mode": "normal",
                        "opacity": 1.0,
                        "offset": { "x": 50, "y": 50 },
                        "composite": "over"
                    }),
                    inputs: vec![
                        PortRef::Input { id: InputId(0) },
                        PortRef::Node { id: NodeId(1) },
                    ],
                    seed: 2,
                    enabled: true,
                    meta: None,
                },
            ],
            outputs: vec![OutputSpec {
                id: OutputId(0),
                from: PortRef::Node { id: NodeId(2) },
                format: FormatChoice::Keep,
                quantize: None,
                expand: Expand::One,
            }],
            next_id: 3,
            working_color_space: None,
        }
    };

    let shapes = BTreeMap::from([(InputId(0), bg.shape())]);
    let input_map = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(bg, Default::default()).unwrap(),
    )]);

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(3)
        .build()
        .unwrap();

    pool.install(|| {
        let mut cache = NodeCache::new(512 << 20);
        let g0 = make_graph(0);
        let p0 = engine.compile(&g0, &shapes).unwrap();
        let l0 = engine.plan_level(&p0, 2).unwrap();
        assert_eq!(l0.plan.level(), 2);
        let _ = engine
            .render_cached(
                &l0.plan,
                &input_map,
                &mut cache,
                &RenderOptions::default(),
                &NoMonitor,
            )
            .unwrap();

        let mut samples_ms = Vec::with_capacity(20);
        for i in 1..=20 {
            let gi = make_graph(i);
            let t0 = Instant::now();
            let pi = engine.compile(&gi, &shapes).unwrap();
            let li = engine.plan_level(&pi, 2).unwrap();
            assert_eq!(li.plan.level(), 2);
            let _ = engine
                .render_cached(
                    &li.plan,
                    &input_map,
                    &mut cache,
                    &RenderOptions::default(),
                    &NoMonitor,
                )
                .unwrap();
            samples_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        samples_ms.sort_by(|a, b| a.total_cmp(b));
        let p50 = samples_ms[samples_ms.len() / 2];
        let p95 = samples_ms[(samples_ms.len() * 95).div_ceil(100) - 1];
        eprintln!(
            "[M25 Stage 2 24MP level-2 full-bleed gradient shape preview, 3T] p50={p50:.2} ms, p95={p95:.2} ms, max={:.2} ms",
            samples_ms[samples_ms.len() - 1]
        );
        assert!(
            p95 <= 25.0,
            "24MP レベル 2 全面グラデ図形プレビュー p95={p95:.2} ms > 25 ms"
        );
    });
}

/// E87-9（回帰 C1）：高破線数（15 要素奇数長 × 6.5 万周期 ≈ 97.5 万破線 × Round キャップ）での
/// `work_bytes`（共有ストローク輪郭ピーク＋タイル毎 `fill_path` `Path::clone` 計上）が
/// 狭予算 `MemoryBudget` で確実に `EngineError::Limit` 拒否され、通常図形は通過すること。
#[test]
fn e87_9_high_dash_work_bytes_admit_rejects_narrow_budget() {
    let engine = Engine::new().unwrap();
    let high_dash = ShapeRenderParams {
        shape: ShapeKind::Rect {
            width: 100.0,
            height: 100.0,
        },
        fill: VectorFill::None,
        stroke: Some(VectorStroke {
            color: [255, 255, 255, 255],
            width: 4.0,
            align: StrokeAlign::Center,
            cap: StrokeCap::Round,
            join: StrokeJoin::Round,
            miter_limit: 4.0,
            // 15 要素奇数長 -> 30 要素（15 on-dashes/cycle）、period = 0.00615、400 / 0.00615 ≈ 65,040 <= 65,536
            dash: vec![0.000205; 15],
            dash_offset: 0.0,
        }),
        scale_level: 0,
    };
    let g_dash = shape_graph(&high_dash);
    let plan_dash = engine.compile(&g_dash, &BTreeMap::new()).unwrap();
    let out_shape = plan_dash.output_shapes()[0].1;
    let w_dash = ShapeRender::work_bytes(&high_dash, &[], &out_shape);
    assert!(
        w_dash.shared > 128 << 20 && w_dash.per_task > 128 << 20,
        "高破線図形の shared/per_task が保守見積もりされること: {w_dash:?}"
    );
    let narrow_budget = Arc::new(MemoryBudget::new(128 << 20));
    let admit_res = engine.admit(
        &plan_dash,
        &EstimateSpec::new(16),
        &narrow_budget,
        Class::Interactive,
        &NoMonitor,
    );
    assert!(
        matches!(admit_res, Err(EngineError::Limit(_))),
        "128 MiB 予算では高破線図形が描画前に Limit 拒否されること: {admit_res:?}"
    );

    // 通常の非破線図形は 128 MiB 予算で余裕通過すること
    let normal = ShapeRenderParams {
        stroke: Some(solid_stroke(
            [255, 255, 255, 255],
            8.0,
            StrokeAlign::Outside,
        )),
        ..ShapeRenderParams::default()
    };
    let plan_normal = engine
        .compile(&shape_graph(&normal), &BTreeMap::new())
        .unwrap();
    let admit_ok = engine.admit(
        &plan_normal,
        &EstimateSpec::new(16),
        &narrow_budget,
        Class::Interactive,
        &NoMonitor,
    );
    assert!(admit_ok.is_ok(), "通常図形は 128 MiB 予算を通過すること");
}

/// E87-10（回帰 M1）：鋭角三角形＋`StrokeJoin::Miter`＋`dash`＋`Round`/`Square` キャップで
/// ベベル折り返し頂点付近の破線キャップが 1 画素も切り落とされないこと。
#[test]
fn e87_10_miter_dash_sharp_triangle_cap_not_clipped() {
    let sharp_tri = ShapeKind::Path {
        path: VectorPath {
            subpaths: vec![VectorSubpath {
                closed: true,
                nodes: vec![
                    corner(100.0, 0.0),
                    corner(105.0, 200.0),
                    corner(95.0, 200.0),
                ],
            }],
            fill_rule: VectorFillRule::NonZero,
        },
    };
    for (cap, miter_limit, min_top_pad) in [
        (StrokeCap::Round, 4.0, 80i64),
        (StrokeCap::Square, 4.0, 113i64),
        (StrokeCap::Round, 1.0, 80i64),
    ] {
        let p = ShapeRenderParams {
            shape: sharp_tri.clone(),
            fill: VectorFill::None,
            stroke: Some(VectorStroke {
                color: [255, 255, 255, 255],
                width: 80.0,
                align: StrokeAlign::Outside,
                cap,
                join: StrokeJoin::Miter,
                miter_limit,
                dash: vec![10.0, 20.0],
                dash_offset: 0.0,
            }),
            scale_level: 0,
        };
        let b = shape_bounds(&p).unwrap();
        assert!(
            b.origin_y <= -min_top_pad,
            "鋭角頂点の上端余白が十分確保されること ({cap:?}, ml={miter_limit}): {b:?}"
        );
        let r = render_raster(&p);
        assert!(non_transparent_count(&r) > 500);
        // 4 辺の最外周 1px（±1px AA 余白）に非透明画素が 1 つもヒットしていない＝切り落とし 0
        for x in 0..r.width() {
            assert_eq!(
                pixel_at(&r, x, 0)[3],
                0,
                "上端切り落としなし ({cap:?}, ml={miter_limit}, x={x})"
            );
            assert_eq!(
                pixel_at(&r, x, r.height() - 1)[3],
                0,
                "下端切り落としなし ({cap:?}, ml={miter_limit}, x={x})"
            );
        }
        for y in 0..r.height() {
            assert_eq!(
                pixel_at(&r, 0, y)[3],
                0,
                "左端切り落としなし ({cap:?}, ml={miter_limit}, y={y})"
            );
            assert_eq!(
                pixel_at(&r, r.width() - 1, y)[3],
                0,
                "右端切り落としなし ({cap:?}, ml={miter_limit}, y={y})"
            );
        }
    }
}

/// E87-11（回帰 M2 + m1）：閉サブパス＋内側開サブパス混在 `ShapeKind::Path` の Z 順統一（全 3 配置で
/// 開パスが閉パス塗りの手前に可視描画）と境界 `Arrow` 鏃頂点座標検証（ラウンドトリップ不変条件）。
#[test]
fn e87_11_mixed_closed_and_open_subpath_z_order_and_boundary_arrow() {
    // 1) 不透明青正方形 [0,0]..[100,100] の内側に開いたチェックマークサブパスを混在させる
    let mixed = ShapeKind::Path {
        path: VectorPath {
            subpaths: vec![
                VectorSubpath {
                    closed: true,
                    nodes: vec![
                        corner(0.0, 0.0),
                        corner(100.0, 0.0),
                        corner(100.0, 100.0),
                        corner(0.0, 100.0),
                    ],
                },
                VectorSubpath {
                    closed: false,
                    nodes: vec![corner(25.0, 50.0), corner(45.0, 70.0), corner(78.0, 30.0)],
                },
            ],
            fill_rule: VectorFillRule::NonZero,
        },
    };
    for align in [
        StrokeAlign::Center,
        StrokeAlign::Inside,
        StrokeAlign::Outside,
    ] {
        let p = ShapeRenderParams {
            shape: mixed.clone(),
            fill: VectorFill::Solid {
                color: [0, 80, 220, 255],
            },
            stroke: Some(solid_stroke([255, 0, 0, 255], 8.0, align)),
            scale_level: 0,
        };
        let b = shape_bounds(&p).unwrap();
        let r = render_raster(&p);
        // チェックマークの折れ点 (45, 70) は全 3 配置とも手前の赤ストロークで描画されること
        let check_px = pixel_at(&r, (45 - b.origin_x) as u32, (70 - b.origin_y) as u32);
        assert_eq!(
            check_px,
            [255, 0, 0, 255],
            "開パスは閉パス塗りの手前に描画されること ({align:?}): {check_px:?}"
        );
        // チェックマークから離れた内部 (85, 85) は青塗りのまま
        let fill_px = pixel_at(&r, (85 - b.origin_x) as u32, (85 - b.origin_y) as u32);
        assert_eq!(
            fill_px,
            [0, 80, 220, 255],
            "閉パス塗りも保持されること ({align:?}): {fill_px:?}"
        );
    }

    // 2) 境界 Arrow の鏃翼頂点が ±32768 を超える場合は validate_shape_kind が事前拒否する（m1）
    let engine = Engine::new().unwrap();
    let bad_arrow = ShapeKind::Arrow {
        x1: 32_768.0,
        y1: 0.0,
        x2: 32_768.0,
        y2: 100.0,
        head_length: 20.0,
        head_width: 500.0,
        start_head: false,
        end_head: true,
    };
    let issues = engine
        .compile(
            &shape_graph(&ShapeRenderParams {
                shape: bad_arrow.clone(),
                ..ShapeRenderParams::default()
            }),
            &BTreeMap::new(),
        )
        .err()
        .expect("鏃翼頂点が 32768 を超える Arrow は拒否されること");
    assert!(issues.0.iter().any(|i| i.code == IssueCode::OutOfRange));
    assert!(validate_shape_kind(&bad_arrow).is_err());

    // ちょうど境界内に収まる Arrow は受理され、shape_to_vector_path -> ShapeKind::Path も受理される
    let ok_arrow = ShapeKind::Arrow {
        x1: 32_518.0,
        y1: 0.0,
        x2: 32_518.0,
        y2: 100.0,
        head_length: 20.0,
        head_width: 500.0,
        start_head: false,
        end_head: true,
    };
    validate_shape_kind(&ok_arrow).unwrap();
    let roundtrip_path = ShapeKind::Path {
        path: shape_to_vector_path(&ok_arrow),
    };
    validate_shape_kind(&roundtrip_path).unwrap();
}

/// E87-12（回帰 m3）：4 タイル角 `(256, 256)` を跨ぐ大寸図形（> 300×300）で
/// `Outside` シーム 0・`Inside` Mask クリップ・線形グラデーション連続性・1/3/16T 決定性を常時検証。
#[test]
fn e87_12_four_tile_corner_256_crossing_outside_inside_and_gradient() {
    let engine = Engine::new().unwrap();

    // 1) 420×420 楕円 × Outside ストローク × 不透明塗り（x=256, y=256 の 4 タイル交点を跨ぐ）
    let big_ellipse = ShapeRenderParams {
        shape: ShapeKind::Ellipse {
            width: 420.0,
            height: 420.0,
        },
        fill: VectorFill::Solid {
            color: [0, 190, 90, 255],
        },
        stroke: Some(solid_stroke([240, 40, 40, 255], 12.0, StrokeAlign::Outside)),
        scale_level: 0,
    };
    let b_el = shape_bounds(&big_ellipse).unwrap();
    assert!(b_el.width > 300 && b_el.height > 300);
    let r_el = render_raster(&big_ellipse);
    let cx = 210.0 - b_el.origin_x as f64;
    let cy = 210.0 - b_el.origin_y as f64;
    let mut seam_drops = 0usize;
    let mut checked = 0usize;
    for y in 0..r_el.height() {
        for x in 0..r_el.width() {
            let dx = x as f64 + 0.5 - cx;
            let dy = y as f64 + 0.5 - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            if (204.0..=216.0).contains(&dist) {
                checked += 1;
                if pixel_at(&r_el, x, y)[3] < 254 {
                    seam_drops += 1;
                }
            }
        }
    }
    assert!(checked > 4000);
    assert_eq!(
        seam_drops, 0,
        "4 タイル跨ぎ楕円の Outside 曲線境界にシームなし"
    );

    // 2) 400×400 角丸矩形 × Inside ストローク × 線形グラデ（x=255|256, y=255|256 境界の連続性＋1/3/16T 一致）
    let big_grad = ShapeRenderParams {
        shape: ShapeKind::RoundedRect {
            width: 400.0,
            height: 400.0,
            radius: 60.0,
        },
        fill: VectorFill::LinearGradient {
            start: [0.0, 0.0],
            end: [1.0, 1.0],
            stops: vec![
                GradientStop {
                    offset: 0.0,
                    color: [255, 60, 40, 255],
                },
                GradientStop {
                    offset: 1.0,
                    color: [30, 120, 255, 255],
                },
            ],
        },
        stroke: Some(solid_stroke([255, 240, 80, 255], 10.0, StrokeAlign::Inside)),
        scale_level: 0,
    };
    let r_grad = render_raster(&big_grad);
    assert!(r_grad.width() > 300 && r_grad.height() > 300);
    // 外枠 1px は完全透明（Inside クリップ 0px はみ出し）
    assert_eq!(pixel_at(&r_grad, 0, 256)[3], 0);
    assert_eq!(pixel_at(&r_grad, 256, 0)[3], 0);
    // タイル境界 (255, 256) ⇔ (256, 256) および (256, 255) ⇔ (256, 256) のグラデーション段差が 2 以下
    let p_l = pixel_at(&r_grad, 255, 256);
    let p_c = pixel_at(&r_grad, 256, 256);
    let p_t = pixel_at(&r_grad, 256, 255);
    assert_eq!((p_l[3], p_c[3], p_t[3]), (255, 255, 255));
    for ch in 0..3 {
        assert!(
            p_l[ch].abs_diff(p_c[ch]) <= 2,
            "x=255|256 タイル境界でグラデーション連続: {p_l:?} vs {p_c:?}"
        );
        assert!(
            p_t[ch].abs_diff(p_c[ch]) <= 2,
            "y=255|256 タイル境界でグラデーション連続: {p_t:?} vs {p_c:?}"
        );
    }

    // 4 タイル跨ぎの 1/3/16 スレッド 1 ビット完全一致
    let plan = engine
        .compile(&shape_graph(&big_grad), &BTreeMap::new())
        .unwrap();
    let mut digests = Vec::new();
    for threads in [1usize, 3, 16] {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap();
        let d = pool.install(|| {
            engine
                .render(&plan, &BTreeMap::new(), &NoMonitor)
                .unwrap()
                .outputs[0]
                .value
                .digest()
                .unwrap()
        });
        digests.push(d);
    }
    assert_eq!(digests[0], digests[1]);
    assert_eq!(digests[0], digests[2]);
}
