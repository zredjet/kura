//! M23 ブラシ・ぼかし・修復のメモリ煙テスト。

use std::collections::BTreeMap;
use std::path::Path;

use kura_engine::codec::CodecSet;
use kura_engine::doc::{DecodeOptions, InputId, OutputId};
use kura_engine::render::InputValue;
use kura_engine::render::estimate::{EstimateSpec, Sink, Source};
use kura_engine::testgen::InputGen;
use kura_engine::value::PixelFormat;
use kura_engine::{Digest, Graph, NoMonitor, Value};
use kura_test_support::testing::single_node_graph;
use serde_json::json;

use super::audio::RESULT_MARK;
use super::batch::BUDGET_ENV;
use super::harness::*;

/// M23 段 7 共通：柔らかいブラシ＋角度グラデーション＋ぼかしブラシを並べた `paint.actions` v2 文書。
pub(super) fn m23_soft_and_gradient_graph(w: u32, h: u32) -> Graph {
    use kura_engine::geom::{FIXED_SCALE, IPoint};
    use kura_engine::paint::{
        BlurSharpenKind, BrushShape, FixedPointList, GradientKind, GradientStop, PaintAction,
        PaintColor, RetouchKind, SoftBlendMode, SoftBrush, SoftTool,
    };
    let wi = i64::from(w);
    let hi = i64::from(h);
    let pts: Vec<IPoint> = (0..40i64)
        .map(|k| IPoint {
            x: (wi / 8 + k * (wi * 3 / 4) / 40) * FIXED_SCALE,
            y: (hi / 3 + (k % 5) * (hi / 20)) * FIXED_SCALE,
        })
        .collect();
    let soft = PaintAction::SoftStroke {
        tool: SoftTool::Brush,
        color: Some(PaintColor::Rgba([220, 96, 48, 255])),
        blend: SoftBlendMode::Normal,
        brush: SoftBrush {
            shape: BrushShape::Circle,
            size: if w >= 2000 { 128 } else { 48 },
            hardness: 50,
            spacing: 15,
        },
        flow: 60,
        opacity: 80,
        frame: 0,
        points: FixedPointList(pts),
    };
    let grad = PaintAction::Gradient {
        kind: GradientKind::Angular,
        start: IPoint {
            x: (wi / 2) * FIXED_SCALE,
            y: (hi / 2) * FIXED_SCALE,
        },
        end: IPoint {
            x: (wi * 3 / 4) * FIXED_SCALE,
            y: (hi / 2) * FIXED_SCALE,
        },
        stops: vec![
            GradientStop {
                pos: 0,
                color: [20, 40, 80, 128],
            },
            GradientStop {
                pos: 32_768,
                color: [240, 180, 60, 128],
            },
            GradientStop {
                pos: 65_535,
                color: [20, 40, 80, 128],
            },
        ],
        opacity: 40,
        blend: SoftBlendMode::Overlay,
        dither: true,
        frame: 0,
    };
    let blur = PaintAction::Retouch {
        kind: RetouchKind::BlurSharpen {
            kind: BlurSharpenKind::Blur,
            strength: 60,
        },
        brush: SoftBrush {
            shape: BrushShape::Circle,
            size: if w >= 2000 { 64 } else { 32 },
            hardness: 50,
            spacing: 15,
        },
        points: FixedPointList(vec![
            IPoint {
                x: (wi / 4) * FIXED_SCALE,
                y: (hi / 2) * FIXED_SCALE,
            },
            IPoint {
                x: (wi / 2) * FIXED_SCALE,
                y: (hi / 2) * FIXED_SCALE,
            },
        ]),
        carry_rem: 0,
        skip_first: false,
        prev_dab: None,
        frame: 0,
    };
    single_node_graph("paint.actions", 2, json!({ "actions": [soft, grad, blur] })).unwrap()
}

/// M23 段 7 共通：修復ブラシ（`RetouchKind::Heal`）単体の `paint.actions` v2 文書。
#[allow(clippy::too_many_arguments)]
pub(super) fn m23_heal_graph(
    _w: u32,
    _h: u32,
    size: u16,
    x0: i64,
    y0: i64,
    x1: i64,
    y1: i64,
    delta: Option<(i64, i64)>,
) -> Graph {
    use kura_engine::geom::{FIXED_SCALE, IPoint};
    use kura_engine::paint::{
        BrushShape, FixedPointList, HealMode, PaintAction, RetouchKind, SoftBrush,
    };
    let mode = match delta {
        Some((dx, dy)) => HealMode::Source {
            delta: IPoint {
                x: dx * FIXED_SCALE,
                y: dy * FIXED_SCALE,
            },
        },
        None => HealMode::Spot,
    };
    let heal = PaintAction::Retouch {
        kind: RetouchKind::Heal { mode },
        brush: SoftBrush {
            shape: BrushShape::Circle,
            size,
            hardness: 50,
            spacing: 15,
        },
        points: FixedPointList(vec![
            IPoint {
                x: x0 * FIXED_SCALE,
                y: y0 * FIXED_SCALE,
            },
            IPoint {
                x: x1 * FIXED_SCALE,
                y: y1 * FIXED_SCALE,
            },
        ]),
        carry_rem: 0,
        skip_first: false,
        prev_dab: None,
        frame: 0,
    };
    single_node_graph("paint.actions", 2, json!({ "actions": [heal] })).unwrap()
}

/// M23 段 7 共通：背景 `root_paint_node`（`paint.actions` v2）＋`LayerKind::Image`（`InputRole::Fixed`
/// ＋非破壊 `paint_node`）を持つレイヤー文書を組み立てる。戻り値は `(graph, bg_paint, img_paint)`。
pub(super) fn m23_layered_bg_and_image_doc(
    fixed_hash: Digest,
    ox: i64,
    oy: i64,
) -> (Graph, kura_engine::doc::NodeId, kura_engine::doc::NodeId) {
    use kura_engine::doc::{
        Expand, FormatChoice, InputRole, InputSlot, LayerRole, Node, NodeId, NodeMeta, OutputSpec,
        PortRef, RULES, SCHEMA,
    };
    let mut g = Graph {
        schema: SCHEMA,
        rules: RULES,
        inputs: vec![
            InputSlot {
                id: InputId(0),
                role: InputRole::Primary,
                decode: DecodeOptions::default(),
            },
            InputSlot {
                id: InputId(1),
                role: InputRole::Fixed { hash: fixed_hash },
                decode: DecodeOptions::default(),
            },
        ],
        nodes: Vec::new(),
        outputs: vec![OutputSpec {
            id: OutputId(0),
            from: PortRef::Input { id: InputId(0) },
            format: FormatChoice::Keep,
            quantize: None,
            expand: Expand::One,
        }],
        next_id: 1,
        working_color_space: None,
    };
    let bg_paint = NodeId(1);
    g.nodes.push(Node {
        id: bg_paint,
        op: "paint.actions".into(),
        v: 2,
        params: json!({ "actions": [] }),
        inputs: vec![PortRef::Input { id: InputId(0) }],
        seed: 0,
        enabled: true,
        meta: None,
    });
    let img_paint = NodeId(2);
    g.nodes.push(Node {
        id: img_paint,
        op: "paint.actions".into(),
        v: 2,
        params: json!({ "actions": [] }),
        inputs: vec![PortRef::Input { id: InputId(1) }],
        seed: 0,
        enabled: true,
        meta: None,
    });
    let blend = NodeId(3);
    g.nodes.push(Node {
        id: blend,
        op: "layer.blend".into(),
        v: 2,
        params: json!({
            "mode": "normal",
            "opacity": 0.9,
            "offset": { "x": ox, "y": oy },
            "composite": "over",
        }),
        inputs: vec![
            PortRef::Node { id: bg_paint },
            PortRef::Node { id: img_paint },
        ],
        seed: 0,
        enabled: true,
        meta: Some(NodeMeta {
            name: Some("画像レイヤー".into()),
            locked: false,
            role: Some(LayerRole::Image),
        }),
    });
    g.outputs[0].from = PortRef::Node { id: blend };
    g.next_id = 4;
    (g, bg_paint, img_paint)
}

/// M23 段 7 共通：背景 `root_paint_node`＋画像レイヤー文書を `EditorPath`＋`EngineRuntime` で開き、
/// 背景 `root_paint_node`・`LayerKind::Image` への `SoftStroke` 追記と背景への大型 `Heal`（上限近傍 bbox）
/// 適用を通して描画し、クローズ後の予算使用量 0 復帰まで検証する。
pub(super) fn run_m23_layered_editor_flow(
    rt: &kura_core::edit::EngineRuntime,
    bg_val: Value,
    fixed_val: Value,
    level: u8,
    heal_size: u16,
    heal_span: i64,
) -> Result<(u64, u64, u64), kura_engine::EngineError> {
    use kura_engine::budget::default_reserved;
    use kura_engine::geom::{FIXED_SCALE, IPoint};
    use kura_engine::paint::{
        BrushShape, FixedPointList, HealMode, PaintAction, PaintColor, RetouchKind, SoftBlendMode,
        SoftBrush, SoftTool,
    };
    use kura_engine::render::cache::FingerprintedInput;
    use kura_engine::render::estimate::EstimateSpec;
    use kura_engine::session::{CommitMode, Edit};
    use kura_test_support::testing::bench::path::{EditorPath, Step};

    let (bw, bh) = match &bg_val {
        Value::Image(im) => (im.px.width(), im.px.height()),
        _ => {
            return Err(kura_engine::EngineError::Internal(
                "背景値が画像ではありません".into(),
            ));
        }
    };
    let fixed_hash = Digest([0x66; 32]);
    let (graph, bg_paint, img_paint) =
        m23_layered_bg_and_image_doc(fixed_hash, i64::from(bw / 6), i64::from(bh / 6));
    let inputs = BTreeMap::from([
        (
            InputId(0),
            FingerprintedInput::new(bg_val, Digest([0x55; 32]))?,
        ),
        (InputId(1), FingerprintedInput::new(fixed_val, fixed_hash)?),
    ]);
    let want = default_reserved(rt.budget().total());
    rt.budget().set_reserved(want)?;

    let run_inner = || -> Result<u64, kura_engine::EngineError> {
        let mut ed = rt.preview(|e| EditorPath::open(e, &graph, inputs, want, Some(bg_paint)))?;
        let mut lease = rt.open_cache(ed.cache_mut(), want)?;
        let mut max_need = 0u64;

        let render_lv = |ed: &mut EditorPath,
                         lease: &mut kura_engine::render::estimate::CacheLease,
                         max_need: &mut u64|
         -> Result<(), kura_engine::EngineError> {
            rt.preview(|e| ed.plan_view(e, level))?;
            let (plan, ins, cache) = ed.view_parts();
            let held = cache.bytes();
            let spec = EstimateSpec::new(0).all_inputs(plan, Source::Held);
            let est = rt.admit_preview(plan, spec, ins, cache, lease)?;
            *max_need = (*max_need).max(held.saturating_add(est.peak));
            let _ = rt.preview(|e| ed.render_view(e, &NoMonitor))?;
            lease.settle(ed.cache_mut())?;
            Ok(())
        };

        // 初回表示
        render_lv(&mut ed, &mut lease, &mut max_need)?;

        let wi = i64::from(bw);
        let hi = i64::from(bh);
        // 1. 背景 root_paint_node へ柔らかいブラシを 1 本確定
        let soft_bg = serde_json::to_value(PaintAction::SoftStroke {
            tool: SoftTool::Brush,
            color: Some(PaintColor::Rgba([210, 80, 50, 255])),
            blend: SoftBlendMode::Normal,
            brush: SoftBrush {
                shape: BrushShape::Circle,
                size: if bw >= 2000 { 64 } else { 24 },
                hardness: 50,
                spacing: 15,
            },
            flow: 60,
            opacity: 80,
            frame: 0,
            points: FixedPointList(vec![
                IPoint {
                    x: (wi / 5) * FIXED_SCALE,
                    y: (hi / 4) * FIXED_SCALE,
                },
                IPoint {
                    x: (wi / 3) * FIXED_SCALE,
                    y: (hi / 3) * FIXED_SCALE,
                },
            ]),
        })
        .unwrap();
        rt.preview(|e| {
            ed.apply(
                e,
                Step::Commit(
                    Edit::AppendItems {
                        node: bg_paint,
                        field: "actions".into(),
                        items: vec![soft_bg],
                    },
                    CommitMode::Step,
                ),
            )
        })?;
        render_lv(&mut ed, &mut lease, &mut max_need)?;

        // 2. 画像レイヤーの非破壊 paint_node へ柔らかいブラシを 1 本確定
        let soft_img = serde_json::to_value(PaintAction::SoftStroke {
            tool: SoftTool::Brush,
            color: Some(PaintColor::Rgba([40, 180, 220, 255])),
            blend: SoftBlendMode::Screen,
            brush: SoftBrush {
                shape: BrushShape::Circle,
                size: if bw >= 2000 { 64 } else { 24 },
                hardness: 40,
                spacing: 15,
            },
            flow: 70,
            opacity: 85,
            frame: 0,
            points: FixedPointList(vec![
                IPoint {
                    x: 40 * FIXED_SCALE,
                    y: 40 * FIXED_SCALE,
                },
                IPoint {
                    x: 120 * FIXED_SCALE,
                    y: 90 * FIXED_SCALE,
                },
            ]),
        })
        .unwrap();
        rt.preview(|e| {
            ed.apply(
                e,
                Step::Commit(
                    Edit::AppendItems {
                        node: img_paint,
                        field: "actions".into(),
                        items: vec![soft_img],
                    },
                    CommitMode::Step,
                ),
            )
        })?;
        render_lv(&mut ed, &mut lease, &mut max_need)?;

        // 3. 背景 root_paint_node へ大型修復ブラシ（Heal::Source、上限近傍 bbox）を確定
        let hx0 = wi / 3;
        let hy0 = hi / 3;
        let heal_bg = serde_json::to_value(PaintAction::Retouch {
            kind: RetouchKind::Heal {
                mode: HealMode::Source {
                    delta: IPoint {
                        x: -(wi / 6) * FIXED_SCALE,
                        y: -(hi / 6) * FIXED_SCALE,
                    },
                },
            },
            brush: SoftBrush {
                shape: BrushShape::Circle,
                size: heal_size,
                hardness: 50,
                spacing: 15,
            },
            points: FixedPointList(vec![
                IPoint {
                    x: hx0 * FIXED_SCALE,
                    y: hy0 * FIXED_SCALE,
                },
                IPoint {
                    x: (hx0 + heal_span) * FIXED_SCALE,
                    y: (hy0 + heal_span) * FIXED_SCALE,
                },
            ]),
            carry_rem: 0,
            skip_first: false,
            prev_dab: None,
            frame: 0,
        })
        .unwrap();
        rt.preview(|e| {
            ed.apply(
                e,
                Step::Commit(
                    Edit::AppendItems {
                        node: bg_paint,
                        field: "actions".into(),
                        items: vec![heal_bg],
                    },
                    CommitMode::Step,
                ),
            )
        })?;
        render_lv(&mut ed, &mut lease, &mut max_need)?;
        Ok(max_need)
    };

    let res = run_inner();
    let _ = rt.budget().set_reserved(0);
    let max_need = res?;
    let usage = rt.budget().usage()?;
    Ok((max_need, rt.budget().used()?, usage.reserved))
}

/// M23 段 7（NFR-17・E80）：小寸レイヤー文書（背景 `root_paint_node`＋画像レイヤー `paint_node`）での
/// 柔らかいブラシ＋修復ブラシ実行・クローズ後の予算 0 復帰・狭予算 `Limit` 安全拒否の常時スモーク。
pub(super) fn m23_brush_heal_editor_small_smoke() {
    use kura_core::edit::{EngineRuntime, RuntimeConfig};

    let bg = InputGen::Photo {
        w: 512,
        h: 384,
        seed: 231,
    }
    .generate()
    .unwrap();
    let fixed = InputGen::Noise {
        w: 200,
        h: 160,
        fmt: PixelFormat::Rgba8,
        seed: 232,
    }
    .generate()
    .unwrap();

    let rt = EngineRuntime::new(&RuntimeConfig {
        preview_threads: Some(2),
        bulk_threads: Some(TASKS),
        budget: Some(256 * MIB),
        ..RuntimeConfig::default()
    })
    .unwrap();
    let (max_need, used_after, reserved_after) =
        run_m23_layered_editor_flow(&rt, bg.clone(), fixed.clone(), 0, 64, 60).unwrap();
    assert!(max_need > 0);
    assert_eq!(used_after, 0, "エディタ終了後に予算使用量が戻っていません");
    assert_eq!(
        reserved_after, 0,
        "エディタ終了後に予約枠が解放されていません"
    );

    // 狭予算（1 MiB）で落ちずに EngineError::Limit で安全拒否され、予算使用量も 0 に戻る
    let tight = EngineRuntime::new(&RuntimeConfig {
        preview_threads: Some(2),
        bulk_threads: Some(TASKS),
        budget: Some(MIB),
        ..RuntimeConfig::default()
    })
    .unwrap();
    let err = run_m23_layered_editor_flow(&tight, bg, fixed, 0, 64, 60).unwrap_err();
    assert!(matches!(err, kura_engine::EngineError::Limit(_)), "{err:?}");
    assert_eq!(tight.budget().used().unwrap(), 0);
    assert_eq!(tight.budget().usage().unwrap().reserved, 0);
}

/// M23 段 7：24MP 柔らかいブラシ・修復ブラシ（上限近傍）・レイヤーエディタ用子プロセス
/// （`photo_24mp_m23_brush_and_heal_stays_within_budget` が起動）。
pub(super) fn m23_brush_heal_child() {
    use kura_core::edit::{EngineRuntime, RuntimeConfig};

    let (Some(stage), Some(file)) = (std::env::var(CASE_ENV).ok(), std::env::var_os(FILE_ENV))
    else {
        return;
    };
    let budget_bytes: u64 = std::env::var(BUDGET_ENV)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(4096 * MIB);
    if stage == "base" {
        return;
    }
    let photo_path = Path::new(&file);
    let codecs = CodecSet::pinned();
    let rt = EngineRuntime::new(&RuntimeConfig {
        preview_threads: Some(TASKS),
        bulk_threads: Some(TASKS),
        budget: Some(budget_bytes),
        ..RuntimeConfig::default()
    })
    .unwrap();
    let limits = rt.bulk(|e| e.limits().clone());
    let t0 = std::time::Instant::now();

    match stage.as_str() {
        "soft-flat" | "heal-near-max" | "tight-heal" => {
            let g = if stage == "soft-flat" {
                m23_soft_and_gradient_graph(6000, 4000)
            } else {
                // size=256, span=680px → 外接矩形 ~938×938 ≈ 880,000 px² ≤ MAX_HEAL_BBOX_AREA (1,048,576)
                m23_heal_graph(6000, 4000, 256, 2000, 1500, 2680, 2180, Some((-800, -500)))
            };
            let (shape, _) = codecs
                .shape_path(photo_path, "jpeg", &DecodeOptions::default(), &limits)
                .unwrap();
            let plan = rt
                .bulk(|e| e.compile(&g, &BTreeMap::from([(InputId(0), shape)])))
                .unwrap();
            let file_len = std::fs::metadata(photo_path).unwrap().len();
            let png_opts = json!({ "compression": "fast" });
            let spec = EstimateSpec::new(TASKS as u64)
                .digests(true)
                .input(
                    InputId(0),
                    Source::Decode {
                        codecs: &codecs,
                        format: "jpeg",
                    },
                )
                .input_len(InputId(0), file_len)
                .output(
                    OutputId(0),
                    Sink::Encode {
                        codecs: &codecs,
                        format: "png",
                        opts: &png_opts,
                    },
                );
            let admit = rt.admit_bulk(&plan, spec, &NoMonitor);
            if stage == "tight-heal" {
                let err = admit.unwrap_err();
                assert!(matches!(err, kura_engine::EngineError::Limit(_)), "{err:?}");
                assert_eq!(rt.budget().used().unwrap(), 0);
                println!(
                    "{RESULT_MARK}{}",
                    json!({
                        "rejected": "Limit",
                        "used_after": rt.budget().used().unwrap(),
                        "seconds": t0.elapsed().as_secs_f64(),
                    })
                );
                return;
            }
            let admission = admit.expect("4 GiB 予算内で受理される");
            let est_peak = admission.estimate.peak;
            let (val, _) = codecs
                .decode_path(
                    photo_path,
                    "jpeg",
                    &DecodeOptions::default(),
                    &limits,
                    &NoMonitor,
                )
                .unwrap();
            let inputs = BTreeMap::from([(
                InputId(0),
                InputValue {
                    value: val,
                    source: Digest([0x42; 32]),
                },
            )]);
            let rendered = rt.bulk(|e| e.render(&plan, &inputs, &NoMonitor)).unwrap();
            let (png_bytes, _) = codecs
                .encode_bytes(&rendered.outputs[0].value, "png", &png_opts, &NoMonitor)
                .unwrap();
            drop(admission.lease);
            assert_eq!(rt.budget().used().unwrap(), 0);
            println!(
                "{RESULT_MARK}{}",
                json!({
                    "est_peak": est_peak,
                    "out_bytes": png_bytes.len(),
                    "used_after": rt.budget().used().unwrap(),
                    "seconds": t0.elapsed().as_secs_f64(),
                })
            );
        }
        "editor-layered" | "tight-editor" => {
            let (bg_val, _) = codecs
                .decode_path(
                    photo_path,
                    "jpeg",
                    &DecodeOptions::default(),
                    &limits,
                    &NoMonitor,
                )
                .unwrap();
            let fixed_val = InputGen::Noise {
                w: 1500,
                h: 1000,
                fmt: PixelFormat::Rgba8,
                seed: 235,
            }
            .generate()
            .unwrap();
            // 24MP レベル 2 プレビュー＋背景 root_paint_node 上の大型修復（size=256, span=640px → ~898×898）
            let res = run_m23_layered_editor_flow(&rt, bg_val, fixed_val, 2, 256, 640);
            if stage == "tight-editor" {
                let err = res.unwrap_err();
                assert!(matches!(err, kura_engine::EngineError::Limit(_)), "{err:?}");
                assert_eq!(rt.budget().used().unwrap(), 0);
                assert_eq!(rt.budget().usage().unwrap().reserved, 0);
                println!(
                    "{RESULT_MARK}{}",
                    json!({
                        "rejected": "Limit",
                        "used_after": rt.budget().used().unwrap(),
                        "reserved_after": rt.budget().usage().unwrap().reserved,
                        "seconds": t0.elapsed().as_secs_f64(),
                    })
                );
                return;
            }
            let (max_need, used_after, reserved_after) =
                res.expect("4 GiB 予算内で 24MP レイヤー文書＋大型修復が通る");
            assert_eq!(used_after, 0);
            assert_eq!(reserved_after, 0);
            println!(
                "{RESULT_MARK}{}",
                json!({
                    "max_need": max_need,
                    "used_after": used_after,
                    "reserved_after": reserved_after,
                    "seconds": t0.elapsed().as_secs_f64(),
                })
            );
        }
        other => panic!("unknown stage: {other}"),
    }
}

/// M23 段 7（NFR-17・E80）：24MP 写真（6000×4000）に対する柔らかいブラシ＋角度グラデーション＋ぼかし、
/// `MAX_HEAL_BBOX_AREA` 近傍の大型 Poisson 修復（~938×938）、および背景 `root_paint_node`＋画像レイヤー
/// `EditorPath` 編集の実測メモリフットプリントが 4 GiB 予算内かつ `見積もり × 1.25 + 4 MiB` 以下であり、
/// クローズ後に予算使用量が 0 へ復帰し、狭予算 128 MiB では落ちずに `EngineError::Limit` となることを検証する。
/// `MallocSpaceEfficient=1 cargo test --release -p kura-devtools mem_smoke::tests::photo_24mp_m23_brush_and_heal_stays_within_budget -- --ignored --nocapture`
pub(super) fn photo_24mp_m23_brush_and_heal_stays_within_budget() {
    const GIB: u64 = 1 << 30;
    let dir = tempfile::tempdir().unwrap();
    let photo = InputGen::Photo {
        w: 6000,
        h: 4000,
        seed: 42,
    }
    .generate()
    .unwrap();
    let (jpeg, _) = CodecSet::pinned()
        .encode_bytes(&photo, "jpeg", &json!({ "quality": 90 }), &NoMonitor)
        .unwrap();
    let src_path = dir.path().join("photo_24mp_m23.jpg");
    std::fs::write(&src_path, &jpeg).unwrap();
    drop(photo);
    drop(jpeg);

    let exe = std::env::current_exe().unwrap();
    let run = |stage: &str, budget: u64| -> Option<(u64, serde_json::Value)> {
        let out = time_l()
            .arg(&exe)
            .args([
                "--exact",
                "mem_smoke::tests::m23_brush_heal_child",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
                "-q",
            ])
            .env(CASE_ENV, stage)
            .env(FILE_ENV, &src_path)
            .env(BUDGET_ENV, budget.to_string())
            .output()
            .ok()?;
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        let footprint = stderr
            .lines()
            .find(|l| l.contains("peak memory footprint"))
            .and_then(|l| l.split_whitespace().next())
            .and_then(|n| n.parse().ok())?;
        assert!(out.status.success(), "{stage}: {stderr}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let got = stdout
            .lines()
            .find_map(|l| l.strip_prefix(RESULT_MARK))
            .and_then(|l| serde_json::from_str(l).ok())
            .unwrap_or_else(|| json!({}));
        Some((footprint, got))
    };

    let Some((base, _)) = run("base", 4 * GIB) else {
        eprintln!("/usr/bin/time -l が使えないため M23 24MP 実測を見送ります");
        return;
    };

    for (stage, label) in [
        (
            "soft-flat",
            "24MP 柔らかいブラシ＋角度グラデ＋ぼかし（通し保存）",
        ),
        (
            "heal-near-max",
            "24MP 大型修復 Poisson ~938×938（通し保存）",
        ),
    ] {
        let (peak, got) = run(stage, 4 * GIB).unwrap();
        let used = peak.saturating_sub(base);
        let est_peak = got["est_peak"].as_u64().unwrap_or(0);
        let limit = bound(est_peak);
        eprintln!(
            "{label}（予算 4 GiB）: 通し {:.1} MiB（基準 {:.1} MiB）・見積 {:.1} MiB・上限 {:.1} MiB・終了後使用 {} B・{:.2} 秒",
            mib(used),
            mib(base),
            mib(est_peak),
            mib(limit),
            got["used_after"].as_u64().unwrap_or(u64::MAX),
            got["seconds"].as_f64().unwrap_or(0.0),
        );
        assert!(used <= 4 * GIB, "{stage}: {:.1} MiB > 4 GiB", mib(used));
        assert!(
            used <= limit,
            "{stage}: {:.1} MiB > 見積上限 {:.1} MiB",
            mib(used),
            mib(limit)
        );
        assert_eq!(got["used_after"].as_u64(), Some(0));
    }

    // レイヤー文書（背景 root_paint_node＋画像レイヤー）での 24MP レベル 2 エディタ編集＋クローズ後 0 復帰
    {
        let (peak, got) = run("editor-layered", 4 * GIB).unwrap();
        let used = peak.saturating_sub(base);
        let max_need = got["max_need"].as_u64().unwrap_or(0);
        let limit = bound(max_need);
        eprintln!(
            "24MP レイヤー文書エディタ（背景 root_paint_node＋画像レイヤー＋大型修復 ~898×898）: 通し {:.1} MiB（基準 {:.1} MiB）・見積最大 {:.1} MiB・上限 {:.1} MiB・終了後使用/予約枠 {}/{} B・{:.2} 秒",
            mib(used),
            mib(base),
            mib(max_need),
            mib(limit),
            got["used_after"].as_u64().unwrap_or(u64::MAX),
            got["reserved_after"].as_u64().unwrap_or(u64::MAX),
            got["seconds"].as_f64().unwrap_or(0.0),
        );
        assert!(
            used <= 4 * GIB,
            "editor-layered: {:.1} MiB > 4 GiB",
            mib(used)
        );
        assert!(
            used <= limit,
            "editor-layered: {:.1} MiB > 見積上限 {:.1} MiB",
            mib(used),
            mib(limit)
        );
        assert_eq!(got["used_after"].as_u64(), Some(0));
        assert_eq!(got["reserved_after"].as_u64(), Some(0));
    }

    // 狭予算 128 MiB での安全拒否（通し保存・レイヤーエディタ双方）
    for (stage, label) in [
        ("tight-heal", "24MP 大型修復 狭予算 128 MiB"),
        ("tight-editor", "24MP レイヤー文書エディタ 狭予算 128 MiB"),
    ] {
        let (tight_peak, tight_got) = run(stage, 128 * MIB).unwrap();
        let tight_used = tight_peak.saturating_sub(base);
        eprintln!(
            "{label}: 結果 {}・ピーク {:.1} MiB・終了後使用 {} B・{:.2} 秒",
            tight_got["rejected"],
            mib(tight_used),
            tight_got["used_after"].as_u64().unwrap_or(u64::MAX),
            tight_got["seconds"].as_f64().unwrap_or(0.0),
        );
        assert_eq!(tight_got["rejected"], "Limit");
        assert_eq!(tight_got["used_after"].as_u64(), Some(0));
    }
}
