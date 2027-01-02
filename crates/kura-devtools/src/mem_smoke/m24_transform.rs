//! M24 自由変形・ワープ・遠近のメモリ煙テスト。

use std::collections::BTreeMap;
use std::path::Path;

use kura_engine::codec::CodecSet;
use kura_engine::doc::{DecodeOptions, InputId, OutputId};
use kura_engine::render::InputValue;
use kura_engine::render::estimate::{EstimateSpec, Sink, Source};
use kura_engine::testgen::InputGen;
use kura_engine::value::PixelFormat;
use kura_engine::{Digest, Graph, NoMonitor, Value};
use serde_json::json;

use super::audio::RESULT_MARK;
use super::batch::BUDGET_ENV;
use super::harness::*;

/// M24 段 7：常時 CI `cases()` 用 4 操作通しグラフ（`image.perspective(sliders/crop)` →
/// `image.transform(expand)` → `image.warp(8×8, keep)` → `image.liquify` 多ストローク）。
pub(super) fn m24_transform_small_ci_graph(w: u32, h: u32) -> Graph {
    let mut g = Graph::new_single();
    g.push_linear(
        "image.perspective",
        1,
        json!({
            "mode": "sliders",
            "vertical": 10.0,
            "horizontal": -8.0,
            "aspect": 0.0,
            "quad": [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
            "canvas": "crop",
            "filter": "lanczos3"
        }),
        0,
    )
    .unwrap();
    let tail = m24_transform_full_save_graph(w, h);
    for n in tail.nodes {
        g.push_linear(&n.op, n.v, n.params, n.seed).unwrap();
    }
    g
}

/// M24 段 7：24MP 通し保存用の変形グラフ（`image.transform(expand)` → `image.warp(8×8, keep)` →
/// `image.liquify` 多ストローク［`push`＋`twirlCw`＋`bloat`＋`reconstruct`］）。
pub(super) fn m24_transform_full_save_graph(w: u32, h: u32) -> Graph {
    use kura_engine::geom::{FIXED_SCALE, IPoint};
    use kura_engine::ops::image::liquify::{LiquifyStroke, LiquifyTool};
    use kura_engine::paint::FixedPointList;

    let mut g = Graph::new_single();
    let tx = g
        .push_linear(
            "image.transform",
            1,
            json!({
                "corners": [[-0.03, 0.02], [1.02, -0.02], [0.99, 1.03], [0.01, 0.98]],
                "canvas": "expand",
                "outside": "transparent",
                "filter": "lanczos3"
            }),
            1,
        )
        .unwrap();
    let _ = tx;

    let mut warp_pts: Vec<[f64; 2]> = Vec::with_capacity(81);
    for r in 0..=8 {
        let v = r as f64 / 8.0;
        for c in 0..=8 {
            let u = c as f64 / 8.0;
            let du = if c > 0 && c < 8 {
                0.035 * (0.5 - v) * if (c + r) % 2 == 0 { 1.0 } else { -0.8 }
            } else {
                0.0
            };
            let dv = if r > 0 && r < 8 {
                0.035 * (u - 0.5) * if r % 2 == 1 { 1.0 } else { -0.7 }
            } else {
                0.0
            };
            warp_pts.push([u + du, v + dv]);
        }
    }
    g.push_linear(
        "image.warp",
        1,
        json!({
            "cols": 8,
            "rows": 8,
            "points": warp_pts,
            "canvas": "keep",
            "outside": "transparent",
            "filter": "lanczos3"
        }),
        2,
    )
    .unwrap();

    let wf = f64::from(w.max(64));
    let hf = f64::from(h.max(64));
    let sz: u16 = if w >= 2000 { 128 } else { 32 };
    let pt = |fx: f64, fy: f64| IPoint {
        x: (fx * wf * FIXED_SCALE as f64).round() as i64,
        y: (fy * hf * FIXED_SCALE as f64).round() as i64,
    };
    let strokes = vec![
        LiquifyStroke {
            tool: LiquifyTool::Push,
            size: sz,
            hardness: 55,
            strength: 80,
            spacing: 15,
            points: FixedPointList(vec![
                pt(0.15, 0.25),
                pt(0.35, 0.30),
                pt(0.55, 0.28),
                pt(0.75, 0.35),
            ]),
            carry_rem: 0,
            skip_first: false,
            prev_dab: None,
        },
        LiquifyStroke {
            tool: LiquifyTool::TwirlCw,
            size: sz,
            hardness: 50,
            strength: 75,
            spacing: 15,
            points: FixedPointList(vec![pt(0.40, 0.55), pt(0.45, 0.58), pt(0.52, 0.60)]),
            carry_rem: 0,
            skip_first: false,
            prev_dab: None,
        },
        LiquifyStroke {
            tool: LiquifyTool::Bloat,
            size: sz,
            hardness: 45,
            strength: 70,
            spacing: 15,
            points: FixedPointList(vec![pt(0.68, 0.65), pt(0.72, 0.68)]),
            carry_rem: 0,
            skip_first: false,
            prev_dab: None,
        },
        LiquifyStroke {
            tool: LiquifyTool::Reconstruct,
            size: sz,
            hardness: 60,
            strength: 50,
            spacing: 15,
            points: FixedPointList(vec![pt(0.20, 0.27), pt(0.40, 0.30)]),
            carry_rem: 0,
            skip_first: false,
            prev_dab: None,
        },
    ];
    g.push_linear(
        "image.liquify",
        1,
        json!({
            "strokes": strokes,
            "filter": "lanczos3",
            "edge": "clamp"
        }),
        3,
    )
    .unwrap();
    g
}

/// M24 段 7：レイヤーエディタ用グラフ（背景 `image.liquify` ＋ 画像レイヤー `image.transform(expand)`
/// → `image.warp(4×4, keep)` → `layer.blend` ＋ 選択範囲内画素変形 `SelectionTransform` ダイヤモンド）。
pub(super) fn m24_transform_layered_doc(
    w: u32,
    h: u32,
    fixed_hash: Digest,
) -> (Graph, kura_engine::doc::NodeId, kura_engine::doc::NodeId) {
    use kura_engine::doc::{InputRole, InputSlot, LayerRole, Node, NodeId, NodeMeta, PortRef};
    use kura_engine::geom::{FIXED_SCALE, IPoint};
    use kura_engine::ops::image::liquify::{LiquifyStroke, LiquifyTool};
    use kura_engine::paint::FixedPointList;

    let mut g = Graph::new_single();
    g.inputs.push(InputSlot {
        id: InputId(1),
        role: InputRole::Fixed { hash: fixed_hash },
        decode: DecodeOptions::default(),
    });
    let mut add = |op: &str,
                   v: u16,
                   params: serde_json::Value,
                   inputs: Vec<PortRef>,
                   seed: u64,
                   meta: Option<NodeMeta>|
     -> NodeId {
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
            meta,
        });
        id
    };

    let wf = f64::from(w.max(64));
    let hf = f64::from(h.max(64));
    let sz: u16 = if w >= 2000 { 96 } else { 24 };
    let pt = |fx: f64, fy: f64| IPoint {
        x: (fx * wf * FIXED_SCALE as f64).round() as i64,
        y: (fy * hf * FIXED_SCALE as f64).round() as i64,
    };
    let init_stroke = LiquifyStroke {
        tool: LiquifyTool::Push,
        size: sz,
        hardness: 50,
        strength: 75,
        spacing: 15,
        points: FixedPointList(vec![pt(0.20, 0.30), pt(0.35, 0.34), pt(0.50, 0.38)]),
        carry_rem: 0,
        skip_first: false,
        prev_dab: None,
    };
    let bg_liquify = add(
        "image.liquify",
        1,
        json!({
            "strokes": [init_stroke],
            "filter": "lanczos3",
            "edge": "clamp"
        }),
        vec![PortRef::Input { id: InputId(0) }],
        1,
        None,
    );

    let img_tx = add(
        "image.transform",
        1,
        json!({
            "corners": [[-0.02, 0.02], [1.03, -0.01], [0.98, 1.02], [0.01, 0.99]],
            "canvas": "expand",
            "outside": "transparent",
            "filter": "lanczos3"
        }),
        vec![PortRef::Input { id: InputId(1) }],
        2,
        None,
    );
    let mut warp_pts: Vec<[f64; 2]> = Vec::with_capacity(25);
    for r in 0..=4 {
        let v = r as f64 / 4.0;
        for c in 0..=4 {
            let u = c as f64 / 4.0;
            let du = if c > 0 && c < 4 {
                if (c + r) % 2 == 0 { 0.03 } else { -0.025 }
            } else {
                0.0
            };
            let dv = if r > 0 && r < 4 {
                if r % 2 == 1 { 0.025 } else { -0.02 }
            } else {
                0.0
            };
            warp_pts.push([u + du, v + dv]);
        }
    }
    let img_warp = add(
        "image.warp",
        1,
        json!({
            "cols": 4,
            "rows": 4,
            "points": warp_pts,
            "canvas": "keep",
            "outside": "transparent",
            "filter": "lanczos3"
        }),
        vec![PortRef::Node { id: img_tx }],
        3,
        None,
    );
    let blend = add(
        "layer.blend",
        2,
        json!({
            "mode": "normal",
            "opacity": 0.9,
            "offset": { "x": i64::from(w / 6), "y": i64::from(h / 6) },
            "composite": "over"
        }),
        vec![
            PortRef::Node { id: bg_liquify },
            PortRef::Node { id: img_warp },
        ],
        4,
        Some(NodeMeta {
            name: Some("画像レイヤー".into()),
            locked: false,
            role: Some(LayerRole::Image),
        }),
    );

    // 選択範囲内画素の自由変形 1 単位ダイヤモンド（外殻 mix role=SelectionTransform）
    let prev = PortRef::Node { id: blend };
    let m_id = add(
        "mask.color_range",
        1,
        json!({
            "color": [110, 140, 180],
            "tolerance": 40,
            "softness": 12,
            "format": "gray8"
        }),
        vec![prev],
        5,
        None,
    );
    let m_inv = add(
        "mask.refine",
        1,
        json!({ "morph": 0, "feather": 0.0, "invert": true }),
        vec![PortRef::Node { id: m_id }],
        6,
        None,
    );
    let e_id = add(
        "mask.erase",
        1,
        json!({ "opacity": 1.0 }),
        vec![prev, PortRef::Node { id: m_id }],
        7,
        None,
    );
    let c_id = add(
        "mask.erase",
        1,
        json!({ "opacity": 1.0 }),
        vec![prev, PortRef::Node { id: m_inv }],
        8,
        None,
    );
    let sel_tx = add(
        "image.transform",
        1,
        json!({
            "corners": [[0.02, 0.01], [0.98, 0.03], [0.97, 0.98], [0.01, 0.97]],
            "canvas": "keep",
            "outside": "transparent",
            "filter": "lanczos3"
        }),
        vec![PortRef::Node { id: c_id }],
        9,
        None,
    );
    let f_id = add(
        "layer.blend",
        2,
        json!({
            "mode": "normal",
            "composite": "over",
            "opacity": 1.0,
            "offset": { "x": 0, "y": 0 }
        }),
        vec![PortRef::Node { id: e_id }, PortRef::Node { id: sel_tx }],
        10,
        None,
    );
    let out = add(
        "layer.blend",
        2,
        json!({
            "mode": "normal",
            "composite": "mix",
            "opacity": 1.0,
            "offset": { "x": 0, "y": 0 }
        }),
        vec![prev, PortRef::Node { id: f_id }],
        11,
        Some(NodeMeta {
            name: None,
            locked: false,
            role: Some(LayerRole::SelectionTransform),
        }),
    );
    g.outputs[0].from = PortRef::Node { id: out };
    (g, bg_liquify, img_tx)
}

/// M24 段 7 共通：背景 `image.liquify`（`SparseDispField` `OpState`）＋画像レイヤー `image.transform`＋
/// `image.warp`＋`SelectionTransform` を `EditorPath`＋`EngineRuntime` で開き、
/// `AppendItems`（`push` / `reconstruct`）および `SetParam`（`corners`）描画後にクローズし、
/// 予算使用量・予約枠とも 0 へ復帰する（`OpState` リーク 0）ことを検証する。
pub(super) fn run_m24_layered_editor_flow(
    rt: &kura_core::edit::EngineRuntime,
    bg_val: Value,
    fixed_val: Value,
    level: u8,
) -> Result<(u64, u64, u64), kura_engine::EngineError> {
    use kura_engine::budget::default_reserved;
    use kura_engine::geom::{FIXED_SCALE, IPoint};
    use kura_engine::ops::image::liquify::{LiquifyStroke, LiquifyTool};
    use kura_engine::paint::FixedPointList;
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
    let fixed_hash = Digest([0x77; 32]);
    let (graph, bg_liquify, img_tx) = m24_transform_layered_doc(bw, bh, fixed_hash);
    let inputs = BTreeMap::from([
        (
            InputId(0),
            FingerprintedInput::new(bg_val, Digest([0x76; 32]))?,
        ),
        (InputId(1), FingerprintedInput::new(fixed_val, fixed_hash)?),
    ]);
    let want = default_reserved(rt.budget().total());
    rt.budget().set_reserved(want)?;

    let run_inner = || -> Result<u64, kura_engine::EngineError> {
        let mut ed = rt.preview(|e| EditorPath::open(e, &graph, inputs, want, Some(bg_liquify)))?;
        let mut lease = rt.open_cache(ed.cache_mut(), want)?;
        let mut max_need = 0u64;

        let render_lv = |ed: &mut EditorPath,
                         lease: &mut kura_engine::render::estimate::CacheLease,
                         max_need: &mut u64,
                         lv: u8|
         -> Result<(), kura_engine::EngineError> {
            rt.preview(|e| ed.plan_view(e, lv))?;
            let (plan, ins, cache) = ed.view_parts();
            let held = cache.bytes();
            let spec = EstimateSpec::new(0).all_inputs(plan, Source::Held);
            let est = rt.admit_preview(plan, spec, ins, cache, lease)?;
            *max_need = (*max_need).max(held.saturating_add(est.peak));
            let _ = rt.preview(|e| ed.render_view(e, &NoMonitor))?;
            lease.settle(ed.cache_mut())?;
            Ok(())
        };

        render_lv(&mut ed, &mut lease, &mut max_need, level)?;

        let wf = f64::from(bw.max(64));
        let hf = f64::from(bh.max(64));
        let sz: u16 = if bw >= 2000 { 96 } else { 24 };
        let pt = |fx: f64, fy: f64| IPoint {
            x: (fx * wf * FIXED_SCALE as f64).round() as i64,
            y: (fy * hf * FIXED_SCALE as f64).round() as i64,
        };

        // 1. 背景 image.liquify へ push ストローク追記（OpState SparseDispField 増分更新）
        let push_more = serde_json::to_value(LiquifyStroke {
            tool: LiquifyTool::Push,
            size: sz,
            hardness: 55,
            strength: 80,
            spacing: 15,
            points: FixedPointList(vec![pt(0.45, 0.45), pt(0.58, 0.50), pt(0.70, 0.55)]),
            carry_rem: 0,
            skip_first: false,
            prev_dab: None,
        })
        .unwrap();
        rt.preview(|e| {
            ed.apply(
                e,
                Step::Commit(
                    Edit::AppendItems {
                        node: bg_liquify,
                        field: "strokes".into(),
                        items: vec![push_more],
                    },
                    CommitMode::Step,
                ),
            )
        })?;
        render_lv(&mut ed, &mut lease, &mut max_need, level)?;

        // 2. 背景 image.liquify へ reconstruct ストローク追記
        let rec_stroke = serde_json::to_value(LiquifyStroke {
            tool: LiquifyTool::Reconstruct,
            size: sz,
            hardness: 50,
            strength: 60,
            spacing: 15,
            points: FixedPointList(vec![pt(0.48, 0.46), pt(0.60, 0.51)]),
            carry_rem: 0,
            skip_first: false,
            prev_dab: None,
        })
        .unwrap();
        rt.preview(|e| {
            ed.apply(
                e,
                Step::Commit(
                    Edit::AppendItems {
                        node: bg_liquify,
                        field: "strokes".into(),
                        items: vec![rec_stroke],
                    },
                    CommitMode::Step,
                ),
            )
        })?;
        render_lv(&mut ed, &mut lease, &mut max_need, level)?;

        // 3. 画像レイヤーの image.transform corners を更新
        rt.preview(|e| {
            ed.apply(
                e,
                Step::Preview(Edit::SetParam {
                    node: img_tx,
                    key: "corners".into(),
                    value: json!([[-0.04, 0.03], [1.04, -0.02], [0.97, 1.04], [0.02, 0.97]]),
                }),
            )
        })?;
        render_lv(&mut ed, &mut lease, &mut max_need, level)?;

        // 4. 等倍（100% ズーム、レベル 0）表示も通して等倍 SparseDispField OpState の確保・解放を検証する
        if level > 0 {
            render_lv(&mut ed, &mut lease, &mut max_need, 0)?;
        }

        Ok(max_need)
    };

    let res = run_inner();
    let _ = rt.budget().set_reserved(0);
    let max_need = res?;
    let usage = rt.budget().usage()?;
    Ok((max_need, rt.budget().used()?, usage.reserved))
}

/// M24 段 7（NFR-17・E85）：小寸通し保存（`transform(expand)`＋`warp(8×8)`＋`liquify`）および
/// 小寸レイヤーエディタ（背景 `liquify` `OpState`＋画像レイヤー `transform`＋`warp`＋`SelectionTransform`）での
/// クローズ後予算 0 復帰（`OpState` リーク 0）と狭予算 `Limit` 安全拒否の常時スモーク。
pub(super) fn m24_transform_small_smoke() {
    use kura_core::edit::{EngineRuntime, RuntimeConfig};

    let bg = InputGen::Photo {
        w: 512,
        h: 384,
        seed: 241,
    }
    .generate()
    .unwrap();
    let fixed = InputGen::Noise {
        w: 200,
        h: 160,
        fmt: PixelFormat::Rgba8,
        seed: 242,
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

    // 1. レイヤーエディタ（OpState SparseDispField 確保 → 増分追記 → クローズ後 0/0 B）
    let (max_need, used_after, reserved_after) =
        run_m24_layered_editor_flow(&rt, bg.clone(), fixed.clone(), 0).unwrap();
    assert!(max_need > 0);
    assert_eq!(used_after, 0, "エディタ終了後に予算使用量が戻っていません");
    assert_eq!(
        reserved_after, 0,
        "エディタ終了後に予約枠が解放されていません"
    );

    // 2. 通し保存経路（transform(expand) + warp(8×8) + liquify）
    let g = m24_transform_full_save_graph(512, 384);
    let plan = rt
        .bulk(|e| e.compile(&g, &BTreeMap::from([(InputId(0), bg.shape())])))
        .unwrap();
    let spec = EstimateSpec::new(TASKS as u64)
        .digests(true)
        .all_inputs(&plan, Source::Held);
    let admission = rt.admit_bulk(&plan, spec, &NoMonitor).unwrap();
    let inputs = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: bg.clone(),
            source: Digest([0x78; 32]),
        },
    )]);
    let rendered = rt.bulk(|e| e.render(&plan, &inputs, &NoMonitor)).unwrap();
    assert!(!rendered.outputs.is_empty());
    drop(admission.lease);
    assert_eq!(rt.budget().used().unwrap(), 0);

    // 3. 狭予算（1 MiB）でレイヤーエディタ・通し保存とも落ちずに EngineError::Limit で安全拒否され 0/0 B へ戻る
    let tight = EngineRuntime::new(&RuntimeConfig {
        preview_threads: Some(2),
        bulk_threads: Some(TASKS),
        budget: Some(MIB),
        ..RuntimeConfig::default()
    })
    .unwrap();
    let err_ed = run_m24_layered_editor_flow(&tight, bg.clone(), fixed, 0).unwrap_err();
    assert!(
        matches!(err_ed, kura_engine::EngineError::Limit(_)),
        "{err_ed:?}"
    );
    assert_eq!(tight.budget().used().unwrap(), 0);
    assert_eq!(tight.budget().usage().unwrap().reserved, 0);

    let spec_tight = EstimateSpec::new(TASKS as u64)
        .digests(true)
        .all_inputs(&plan, Source::Held);
    let err_bulk = tight.admit_bulk(&plan, spec_tight, &NoMonitor).unwrap_err();
    assert!(
        matches!(err_bulk, kura_engine::EngineError::Limit(_)),
        "{err_bulk:?}"
    );
    assert_eq!(tight.budget().used().unwrap(), 0);
}

/// M24 段 7：24MP 変形 4 操作（通し保存＋レイヤーエディタ＋狭予算拒否）子プロセス
/// （`photo_24mp_m24_transform_stays_within_budget` が起動）。
pub(super) fn m24_transform_child() {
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
        "full-save" | "tight-save" => {
            let g = m24_transform_full_save_graph(6000, 4000);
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
            if stage == "tight-save" {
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
                    source: Digest([0x44; 32]),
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
                seed: 245,
            }
            .generate()
            .unwrap();
            let res = run_m24_layered_editor_flow(&rt, bg_val, fixed_val, 2);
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
                res.expect("4 GiB 予算内で 24MP 変形レイヤーエディタが通る");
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

/// M24 段 7（NFR-17・E85）：24MP 写真（6000×4000）に対する通し保存
/// （`image.transform(expand)`＋`image.warp(8×8)`＋`image.liquify` 多ストローク）および
/// 24MP レイヤーエディタ（背景 `image.liquify` `OpState`＋画像レイヤー `transform`＋`warp`＋`SelectionTransform`）
/// の実測メモリフットプリントが 4 GiB 予算内かつ `見積もり × 1.25 + 4 MiB` 以下であり、
/// クローズ後に予算使用量・予約枠とも 0 へ復帰し（`SparseDispField` リーク 0）、
/// 狭予算 128 MiB では落ちずに `EngineError::Limit` となることを検証する。
/// `MallocSpaceEfficient=1 cargo test --release -p kura-devtools mem_smoke::tests::photo_24mp_m24_transform_stays_within_budget -- --ignored --nocapture`
pub(super) fn photo_24mp_m24_transform_stays_within_budget() {
    const GIB: u64 = 1 << 30;
    let dir = tempfile::tempdir().unwrap();
    let photo = InputGen::Photo {
        w: 6000,
        h: 4000,
        seed: 44,
    }
    .generate()
    .unwrap();
    let (jpeg, _) = CodecSet::pinned()
        .encode_bytes(&photo, "jpeg", &json!({ "quality": 90 }), &NoMonitor)
        .unwrap();
    let src_path = dir.path().join("photo_24mp_m24.jpg");
    std::fs::write(&src_path, &jpeg).unwrap();
    drop(photo);
    drop(jpeg);

    let exe = std::env::current_exe().unwrap();
    let run = |stage: &str, budget: u64| -> Option<(u64, serde_json::Value)> {
        let out = time_l()
            .arg(&exe)
            .args([
                "--exact",
                "mem_smoke::tests::m24_transform_child",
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
        eprintln!("/usr/bin/time -l が使えないため M24 24MP 実測を見送ります");
        return;
    };

    // 1. 24MP 通し保存（transform(expand) + warp(8×8) + liquify 多ストローク）
    {
        let (peak, got) = run("full-save", 4 * GIB).unwrap();
        let used = peak.saturating_sub(base);
        let est_peak = got["est_peak"].as_u64().unwrap_or(0);
        let limit = bound(est_peak);
        eprintln!(
            "24MP 変形通し保存（transform expand＋warp 8×8＋liquify 多ストローク、予算 4 GiB）: 通し {:.1} MiB（基準 {:.1} MiB）・見積 {:.1} MiB・上限 {:.1} MiB・終了後使用 {} B・{:.2} 秒",
            mib(used),
            mib(base),
            mib(est_peak),
            mib(limit),
            got["used_after"].as_u64().unwrap_or(u64::MAX),
            got["seconds"].as_f64().unwrap_or(0.0),
        );
        assert!(used <= 4 * GIB, "full-save: {:.1} MiB > 4 GiB", mib(used));
        assert!(
            used <= limit,
            "full-save: {:.1} MiB > 見積上限 {:.1} MiB",
            mib(used),
            mib(limit)
        );
        assert_eq!(got["used_after"].as_u64(), Some(0));
    }

    // 2. 24MP レイヤーエディタ（背景 liquify OpState＋画像レイヤー transform＋warp＋SelectionTransform）
    {
        let (peak, got) = run("editor-layered", 4 * GIB).unwrap();
        let used = peak.saturating_sub(base);
        let max_need = got["max_need"].as_u64().unwrap_or(0);
        let limit = bound(max_need);
        eprintln!(
            "24MP 変形レイヤーエディタ（背景 liquify OpState＋画像レイヤー transform/warp＋SelectionTransform、予算 4 GiB）: 通し {:.1} MiB（基準 {:.1} MiB）・見積最大 {:.1} MiB・上限 {:.1} MiB・終了後使用/予約枠 {}/{} B・{:.2} 秒",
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

    // 3. 狭予算 128 MiB での安全拒否（通し保存・レイヤーエディタ双方）
    for (stage, label) in [
        ("tight-save", "24MP 変形通し保存 狭予算 128 MiB"),
        ("tight-editor", "24MP 変形レイヤーエディタ 狭予算 128 MiB"),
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
