//! M26 ML 被写体/人物マスク・背景削除のメモリ煙テスト。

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

/// M26 段 5（常時 CI `cases()` 用）：単一入力 `512×384` で非破壊背景削除グラフ
/// （`image.blank` 透明下地＋`adjust.curves`＋`mask.shape`→`mask.paint`→`mask.refine`→`layer.blend` v2）を
/// 組み、`/usr/bin/time -l` ピーク見積もり検証に通す。
pub(super) fn m26_ml_subject_small_ci_graph(w: u32, h: u32) -> Graph {
    use kura_engine::doc::{Node, NodeId, PortRef};
    use kura_engine::geom::IPoint;
    use kura_engine::ops::mask::paint::{MaskPaintAction, MaskPaintMode};
    use kura_engine::paint::{Brush, BrushShape, PointList};

    let mut g = Graph::new_single();
    let push = |g: &mut Graph,
                op: &str,
                v: u16,
                params: serde_json::Value,
                inputs: Vec<PortRef>,
                seed: u64|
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
            meta: None,
        });
        id
    };

    let fx = 256i64;
    let wi = i64::from(w);
    let hi = i64::from(h);
    let blank = push(
        &mut g,
        "image.blank",
        1,
        json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
        vec![],
        1,
    );
    let curves = push(
        &mut g,
        "adjust.curves",
        1,
        json!({ "master": [[0.0, 0.0], [0.25, 0.20], [0.75, 0.82], [1.0, 1.0]] }),
        vec![PortRef::Input { id: InputId(0) }],
        2,
    );
    let m_shape = push(
        &mut g,
        "mask.shape",
        1,
        json!({
            "kind": "ellipse",
            "rect": {
                "x": (wi / 4) * fx,
                "y": (hi / 6) * fx,
                "w": (wi / 2) * fx,
                "h": (hi * 2 / 3) * fx
            },
            "antialias": true,
            "format": "gray8"
        }),
        vec![PortRef::Input { id: InputId(0) }],
        3,
    );
    let stroke = MaskPaintAction {
        mode: MaskPaintMode::Add,
        value: 255,
        brush: Brush {
            shape: BrushShape::Circle,
            size: 16,
        },
        points: PointList(vec![
            IPoint {
                x: wi / 6,
                y: hi / 2,
            },
            IPoint {
                x: wi / 3,
                y: hi / 2 + 12,
            },
        ]),
    };
    let m_paint = push(
        &mut g,
        "mask.paint",
        1,
        json!({ "actions": [serde_json::to_value(stroke).unwrap()] }),
        vec![PortRef::Node { id: m_shape }],
        4,
    );
    let m_refine = push(
        &mut g,
        "mask.refine",
        1,
        json!({ "morph": 2, "feather": 6.0, "invert": false }),
        vec![PortRef::Node { id: m_paint }],
        5,
    );
    let blend = push(
        &mut g,
        "layer.blend",
        2,
        json!({
            "mode": "normal",
            "opacity": 1.0,
            "offset": { "x": 0, "y": 0 },
            "composite": "over"
        }),
        vec![
            PortRef::Node { id: blank },
            PortRef::Node { id: curves },
            PortRef::Node { id: m_refine },
        ],
        6,
    );
    g.outputs[0].from = PortRef::Node { id: blend };
    g
}

pub(super) struct M26MemDoc {
    graph: Graph,
    mask_paint: kura_engine::doc::NodeId,
    mask_refine: kura_engine::doc::NodeId,
    subj_curves: kura_engine::doc::NodeId,
    blend: kura_engine::doc::NodeId,
}

/// M26 段 5（小寸スモーク＆24MP 実測共通）：3 入力（主写真 `Input(0)`＋固定 ML `Gray8` マスク `Input(1)`＋
/// 差し替え背景 `Input(2)`）の非破壊合成文書（`adjust.tone(bg)`＋`adjust.curves(subj)`＋
/// `mask.paint(ml_mask)`→`mask.refine`→`layer.blend` v2）。
pub(super) fn m26_ml_subject_doc(
    w: u32,
    h: u32,
    mask_hash: Digest,
    repl_bg_hash: Digest,
) -> M26MemDoc {
    use kura_engine::doc::{InputRole, InputSlot, Node, NodeId, PortRef};
    use kura_engine::geom::IPoint;
    use kura_engine::ops::mask::paint::{MaskPaintAction, MaskPaintMode};
    use kura_engine::paint::{Brush, BrushShape, PointList};

    let mut g = Graph::new_single();
    g.inputs.push(InputSlot {
        id: InputId(1),
        role: InputRole::Fixed { hash: mask_hash },
        decode: Default::default(),
    });
    g.inputs.push(InputSlot {
        id: InputId(2),
        role: InputRole::Fixed { hash: repl_bg_hash },
        decode: Default::default(),
    });
    let push = |g: &mut Graph,
                op: &str,
                v: u16,
                params: serde_json::Value,
                inputs: Vec<PortRef>,
                seed: u64|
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
            meta: None,
        });
        id
    };

    let wi = i64::from(w);
    let hi = i64::from(h);
    let bg_tone = push(
        &mut g,
        "adjust.tone",
        1,
        json!({ "contrast": 12.0, "highlights": -10.0, "shadows": 14.0 }),
        vec![PortRef::Input { id: InputId(2) }],
        1,
    );
    let subj_curves = push(
        &mut g,
        "adjust.curves",
        1,
        json!({ "master": [[0.0, 0.0], [0.25, 0.21], [0.75, 0.81], [1.0, 1.0]] }),
        vec![PortRef::Input { id: InputId(0) }],
        2,
    );
    let init_stroke = MaskPaintAction {
        mode: MaskPaintMode::Add,
        value: 255,
        brush: Brush {
            shape: BrushShape::Circle,
            size: if w >= 1000 { 64 } else { 12 },
        },
        points: PointList(vec![
            IPoint {
                x: wi / 8,
                y: hi / 2,
            },
            IPoint {
                x: wi / 5,
                y: hi / 2 + (hi / 40).max(2),
            },
        ]),
    };
    let mask_paint = push(
        &mut g,
        "mask.paint",
        1,
        json!({ "actions": [serde_json::to_value(init_stroke).unwrap()] }),
        vec![PortRef::Input { id: InputId(1) }],
        3,
    );
    let mask_refine = push(
        &mut g,
        "mask.refine",
        1,
        json!({ "morph": 2, "feather": 8.0, "invert": false }),
        vec![PortRef::Node { id: mask_paint }],
        4,
    );
    let blend = push(
        &mut g,
        "layer.blend",
        2,
        json!({
            "mode": "normal",
            "opacity": 1.0,
            "offset": { "x": 0, "y": 0 },
            "composite": "over"
        }),
        vec![
            PortRef::Node { id: bg_tone },
            PortRef::Node { id: subj_curves },
            PortRef::Node { id: mask_refine },
        ],
        5,
    );
    g.outputs[0].from = PortRef::Node { id: blend };
    M26MemDoc {
        graph: g,
        mask_paint,
        mask_refine,
        subj_curves,
        blend,
    }
}

/// M26 段 5 共通：主写真＋固定 ML マスク＋差し替え背景の 3 入力文書を `EditorPath`＋`EngineRuntime` で開き、
/// レベル `level` 初期表示 → `mask.refine` 更新 → `mask.paint` 追記 → `adjust.curves` 更新 →
/// `layer.blend.offset` 移動 → 等倍（100% ズーム）表示後にクローズし、`0 / 0 B` 復帰を検証する。
pub(super) fn run_m26_layered_editor_flow(
    rt: &kura_core::edit::EngineRuntime,
    photo_val: Value,
    ml_mask_val: Value,
    mask_hash: Digest,
    repl_bg_val: Value,
    repl_bg_hash: Digest,
    level: u8,
) -> Result<(u64, u64, u64), kura_engine::EngineError> {
    use kura_engine::budget::default_reserved;
    use kura_engine::geom::IPoint;
    use kura_engine::ops::mask::paint::{MaskPaintAction, MaskPaintMode};
    use kura_engine::paint::{Brush, BrushShape, PointList};
    use kura_engine::render::cache::FingerprintedInput;
    use kura_engine::render::estimate::EstimateSpec;
    use kura_engine::session::{CommitMode, Edit, NodeParamUpdate};
    use kura_test_support::testing::bench::path::{EditorPath, Step};

    let (bw, bh) = match &photo_val {
        Value::Image(im) => (im.px.width(), im.px.height()),
        _ => {
            return Err(kura_engine::EngineError::Internal(
                "主入力値が画像ではありません".into(),
            ));
        }
    };
    let doc = m26_ml_subject_doc(bw, bh, mask_hash, repl_bg_hash);
    let inputs = BTreeMap::from([
        (
            InputId(0),
            FingerprintedInput::new(photo_val, Digest([0x96; 32]))?,
        ),
        (InputId(1), FingerprintedInput::new(ml_mask_val, mask_hash)?),
        (
            InputId(2),
            FingerprintedInput::new(repl_bg_val, repl_bg_hash)?,
        ),
    ]);
    let want = default_reserved(rt.budget().total());
    rt.budget().set_reserved(want)?;

    let run_inner = || -> Result<u64, kura_engine::EngineError> {
        let mut ed =
            rt.preview(|e| EditorPath::open(e, &doc.graph, inputs, want, Some(doc.mask_refine)))?;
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

        // 1. レベル `level` 初期表示
        render_lv(&mut ed, &mut lease, &mut max_need, level)?;

        // 2. ML マスク整え（morph + feather）
        rt.preview(|e| {
            ed.apply(
                e,
                Step::Preview(Edit::SetMultiParams {
                    updates: vec![
                        NodeParamUpdate {
                            node: doc.mask_refine,
                            key: "morph".into(),
                            value: json!(-4),
                        },
                        NodeParamUpdate {
                            node: doc.mask_refine,
                            key: "feather".into(),
                            value: json!(16.0),
                        },
                    ],
                }),
            )
        })?;
        render_lv(&mut ed, &mut lease, &mut max_need, level)?;

        // 3. ML マスクブラシ修正（mask.paint AppendItems）
        let stroke = MaskPaintAction {
            mode: MaskPaintMode::Add,
            value: 255,
            brush: Brush {
                shape: BrushShape::Circle,
                size: if bw >= 1000 { 64 } else { 12 },
            },
            points: PointList(vec![
                IPoint {
                    x: i64::from(bw * 3 / 4),
                    y: i64::from(bh / 3),
                },
                IPoint {
                    x: i64::from(bw * 7 / 8),
                    y: i64::from(bh / 3 + 16),
                },
            ]),
        };
        rt.preview(|e| {
            ed.apply(
                e,
                Step::Commit(
                    Edit::AppendItems {
                        node: doc.mask_paint,
                        field: "actions".into(),
                        items: vec![serde_json::to_value(stroke).unwrap()],
                    },
                    CommitMode::Step,
                ),
            )
        })?;
        render_lv(&mut ed, &mut lease, &mut max_need, level)?;

        // 4. 被写体側トーンカーブ調整
        rt.preview(|e| {
            ed.apply(
                e,
                Step::Preview(Edit::SetParam {
                    node: doc.subj_curves,
                    key: "master".into(),
                    value: json!([[0.0, 0.0], [0.25, 0.16], [0.75, 0.86], [1.0, 1.0]]),
                }),
            )
        })?;
        render_lv(&mut ed, &mut lease, &mut max_need, level)?;

        // 5. 被写体レイヤー移動
        rt.preview(|e| {
            ed.apply(
                e,
                Step::Preview(Edit::SetParam {
                    node: doc.blend,
                    key: "offset".into(),
                    value: json!({ "x": 32, "y": -16 }),
                }),
            )
        })?;
        render_lv(&mut ed, &mut lease, &mut max_need, level)?;

        // 6. 等倍（100% ズーム、レベル 0）表示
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

/// 明瞭な前景被写体（陰影付き球体＋暗青グレー背景）の乗算済み `Rgba8` バッファを合成する
/// （Apple Vision `VNGenerateForegroundInstanceMaskRequest` の 24MP 実機計測用）。
pub(super) fn synth_vision_subject_rgba(w: u32, h: u32) -> Vec<u8> {
    let wu = w as usize;
    let hu = h as usize;
    let mut img = vec![0u8; wu.saturating_mul(hu).saturating_mul(4)];
    let cx = f64::from(w) * 0.5;
    let cy = f64::from(h) * 0.5;
    let rad = f64::from(w.min(h)) * 0.25;
    let rad2 = rad * rad;
    let inv_rad = 1.0 / rad;
    let inv_h = 1.0 / f64::from(h);
    for y in 0..hu {
        let yf = y as f64;
        let dy = yf - cy;
        let dy2 = dy * dy;
        let t = yf * inv_h;
        let bg_r = (24.0 + 18.0 * t) as u8;
        let bg_g = (32.0 + 22.0 * t) as u8;
        let bg_b = (44.0 + 26.0 * t) as u8;
        let row = &mut img[y * wu * 4..(y + 1) * wu * 4];
        if dy2 > rad2 {
            for px in row.as_chunks_mut::<4>().0 {
                px[0] = bg_r;
                px[1] = bg_g;
                px[2] = bg_b;
                px[3] = 255;
            }
            continue;
        }
        for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let dx = x as f64 - cx;
            let d2 = dx * dx + dy2;
            if d2 <= rad2 {
                let z = (rad2 - d2).sqrt() * inv_rad;
                let lx = (-0.4 * (dx * inv_rad) - 0.5 * (dy * inv_rad) + 0.75 * z).clamp(0.15, 1.0);
                px[0] = (245.0 * lx) as u8;
                px[1] = (120.0 * lx) as u8;
                px[2] = (55.0 * lx) as u8;
                px[3] = 255;
            } else {
                px[0] = bg_r;
                px[1] = bg_g;
                px[2] = bg_b;
                px[3] = 255;
            }
        }
    }
    img
}

/// 隣にある `kura-devtools` 実行ファイル（`--kura-ml-worker` ワーカー）のパスを返す。
pub(super) fn ml_worker_devtools_bin() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let bin = exe.parent()?.parent()?.join("kura-devtools");
    bin.is_file().then_some(bin)
}

/// M26 段 5（NFR-17・E94）：小寸 3 入力（主写真＋固定 ML `Gray8` マスク＋差し替え背景）の
/// レイヤーエディタ・通し保存・終了後 `0 / 0 B` 復帰・狭予算 `1 MiB` `EngineError::Limit` 安全拒否の常時スモーク。
pub(super) fn m26_ml_subject_small_smoke() {
    use kura_core::edit::{EngineRuntime, RuntimeConfig};

    let photo = InputGen::Photo {
        w: 512,
        h: 384,
        seed: 261,
    }
    .generate()
    .unwrap();
    let (ml_mask, mask_hash) = crate::bench_edit::ml::synth_ml_subject_mask(512, 384).unwrap();
    let repl_bg = InputGen::Photo {
        w: 512,
        h: 384,
        seed: 262,
    }
    .generate()
    .unwrap();
    let repl_bg_hash = repl_bg.digest().unwrap();

    let rt = EngineRuntime::new(&RuntimeConfig {
        preview_threads: Some(2),
        bulk_threads: Some(TASKS),
        budget: Some(256 * MIB),
        ..RuntimeConfig::default()
    })
    .unwrap();

    // 1. レイヤーエディタ（終了後 0 / 0 B）
    let (max_need, used_after, reserved_after) = run_m26_layered_editor_flow(
        &rt,
        photo.clone(),
        ml_mask.clone(),
        mask_hash,
        repl_bg.clone(),
        repl_bg_hash,
        0,
    )
    .unwrap();
    assert!(max_need > 0);
    assert_eq!(used_after, 0, "エディタ終了後に予算使用量が戻っていません");
    assert_eq!(
        reserved_after, 0,
        "エディタ終了後に予約枠が解放されていません"
    );

    // 2. 通し保存経路
    let doc = m26_ml_subject_doc(512, 384, mask_hash, repl_bg_hash);
    let shapes = BTreeMap::from([
        (InputId(0), photo.shape()),
        (InputId(1), ml_mask.shape()),
        (InputId(2), repl_bg.shape()),
    ]);
    let plan = rt.bulk(|e| e.compile(&doc.graph, &shapes)).unwrap();
    let spec = EstimateSpec::new(TASKS as u64)
        .digests(true)
        .all_inputs(&plan, Source::Held);
    let admission = rt.admit_bulk(&plan, spec, &NoMonitor).unwrap();
    let inputs = BTreeMap::from([
        (
            InputId(0),
            InputValue {
                value: photo.clone(),
                source: Digest([0x97; 32]),
            },
        ),
        (
            InputId(1),
            InputValue {
                value: ml_mask.clone(),
                source: mask_hash,
            },
        ),
        (
            InputId(2),
            InputValue {
                value: repl_bg.clone(),
                source: repl_bg_hash,
            },
        ),
    ]);
    let rendered = rt.bulk(|e| e.render(&plan, &inputs, &NoMonitor)).unwrap();
    assert!(!rendered.outputs.is_empty());
    drop(admission.lease);
    assert_eq!(rt.budget().used().unwrap(), 0);

    // 3. 狭予算（1 MiB）でレイヤーエディタ・通し保存とも落ちずに EngineError::Limit で安全拒否され 0 / 0 B へ戻る
    let tight = EngineRuntime::new(&RuntimeConfig {
        preview_threads: Some(2),
        bulk_threads: Some(TASKS),
        budget: Some(MIB),
        ..RuntimeConfig::default()
    })
    .unwrap();
    let err_ed =
        run_m26_layered_editor_flow(&tight, photo, ml_mask, mask_hash, repl_bg, repl_bg_hash, 0)
            .unwrap_err();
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

/// M26 段 5：24MP ML マスク付き合成（通し保存・レイヤーエディタ・狭予算拒否・実機 Apple Vision ワーカー）
/// 子プロセス（`photo_24mp_m26_ml_subject_stays_within_budget` が起動）。
pub(super) fn m26_ml_subject_child() {
    use kura_core::edit::{EngineRuntime, RuntimeConfig};
    use kura_core::ml_worker::{
        MlColorSpace, MlGenerator, MlMaskOutcome, MlMaskProvider, MlMaskRequest,
        ProcessMlMaskProvider, WORKER_ARG, WorkerCommand,
    };

    let (Some(stage), Some(dir_os)) = (std::env::var(CASE_ENV).ok(), std::env::var_os(FILE_ENV))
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
    let dir = Path::new(&dir_os);
    let photo_path = dir.join("photo_24mp.jpg");
    let mask_path = dir.join("ml_mask_24mp.png");
    let repl_path = dir.join("repl_bg_24mp.jpg");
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
            let mask_hash = Digest(*blake3::hash(&std::fs::read(&mask_path).unwrap()).as_bytes());
            let repl_hash = Digest(*blake3::hash(&std::fs::read(&repl_path).unwrap()).as_bytes());
            let doc = m26_ml_subject_doc(6000, 4000, mask_hash, repl_hash);
            let files: [(InputId, &Path, &str); 3] = [
                (InputId(0), &photo_path, "jpeg"),
                (InputId(1), &mask_path, "png"),
                (InputId(2), &repl_path, "jpeg"),
            ];
            let mut shapes = BTreeMap::new();
            let mut spec = EstimateSpec::new(TASKS as u64).digests(true);
            for &(id, path, fmt) in &files {
                let (shape, _) = codecs
                    .shape_path(path, fmt, &DecodeOptions::default(), &limits)
                    .unwrap();
                shapes.insert(id, shape);
                let len = std::fs::metadata(path).unwrap().len();
                spec = spec
                    .input(
                        id,
                        Source::Decode {
                            codecs: &codecs,
                            format: fmt,
                        },
                    )
                    .input_len(id, len);
            }
            let png_opts = json!({ "compression": "fast" });
            let spec = spec.output(
                OutputId(0),
                Sink::Encode {
                    codecs: &codecs,
                    format: "png",
                    opts: &png_opts,
                },
            );
            let plan = rt.bulk(|e| e.compile(&doc.graph, &shapes)).unwrap();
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
            let mut inputs = BTreeMap::new();
            let sources = [Digest([0x96; 32]), mask_hash, repl_hash];
            for (&(id, path, fmt), src) in files.iter().zip(sources) {
                let (val, _) = codecs
                    .decode_path(path, fmt, &DecodeOptions::default(), &limits, &NoMonitor)
                    .unwrap();
                inputs.insert(
                    id,
                    InputValue {
                        value: val,
                        source: src,
                    },
                );
            }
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
            let (photo_val, _) = codecs
                .decode_path(
                    &photo_path,
                    "jpeg",
                    &DecodeOptions::default(),
                    &limits,
                    &NoMonitor,
                )
                .unwrap();
            let (mask_val, _) = codecs
                .decode_path(
                    &mask_path,
                    "png",
                    &DecodeOptions::default(),
                    &limits,
                    &NoMonitor,
                )
                .unwrap();
            let (repl_val, _) = codecs
                .decode_path(
                    &repl_path,
                    "jpeg",
                    &DecodeOptions::default(),
                    &limits,
                    &NoMonitor,
                )
                .unwrap();
            let mask_hash = mask_val.digest().unwrap();
            let repl_hash = repl_val.digest().unwrap();
            let res = run_m26_layered_editor_flow(
                &rt, photo_val, mask_val, mask_hash, repl_val, repl_hash, 2,
            );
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
                res.expect("4 GiB 予算内で 24MP ML レイヤーエディタが通る");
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
        "vision-worker" => {
            let worker_bin = ml_worker_devtools_bin().expect(
                "target/release/kura-devtools が見つかりません（先に cargo build --release -p kura-devtools を実行してください）",
            );
            let staging_dir = dir.join("ml_staging");
            std::fs::create_dir_all(&staging_dir).unwrap();
            let provider = ProcessMlMaskProvider::new(WorkerCommand::new(worker_bin, [WORKER_ARG]));
            let (w, h) = (6000u32, 4000u32);
            let rgba_template = synth_vision_subject_rgba(w, h);

            let mut fg_runs = Vec::new();
            let mut os_version = String::new();
            let mut compute_device = String::new();
            let mut fg_png_bytes = 0usize;
            let mut fg_nonzero = 0u64;
            for run_idx in 0..3usize {
                let req = MlMaskRequest {
                    generator: MlGenerator::Foreground,
                    color_space: MlColorSpace::DisplayP3,
                    width: w,
                    height: h,
                    rgba_premultiplied: rgba_template.clone(),
                    staging_dir: staging_dir.clone(),
                };
                let start = std::time::Instant::now();
                let outcome = provider.generate_mask(req, &NoMonitor).unwrap();
                let wall_ms = start.elapsed().as_secs_f64() * 1000.0;
                let MlMaskOutcome::Generated(generated) = outcome else {
                    panic!("24MP 前景球体で vision.foreground/1 が Empty を返しました");
                };
                assert_eq!((generated.width, generated.height), (w, h));
                assert!(generated.non_zero_pixels > 0);
                if run_idx == 0 {
                    // 初回のみ Gray8 PNG をデコードして中心前景・四隅背景を検証
                    let (mask_val, _) = codecs
                        .decode(
                            &mut std::io::Cursor::new(&generated.png_bytes),
                            "png",
                            &DecodeOptions::default(),
                            &limits,
                            &NoMonitor,
                        )
                        .unwrap();
                    let Value::Image(im) = mask_val else {
                        panic!("マスク PNG が画像ではありません");
                    };
                    assert_eq!(im.px.format(), PixelFormat::Gray8);
                    assert_eq!((im.px.width(), im.px.height()), (w, h));
                    let rows = im.px.to_rows().unwrap();
                    let center = rows[((h / 2) * w + (w / 2)) as usize];
                    let corner = rows[0];
                    assert!(
                        center >= 128 && corner <= 64,
                        "24MP Vision マスクの内外不一致: center={center}, corner={corner}"
                    );
                    os_version = generated.os_version.clone();
                    compute_device = generated.compute_device.clone();
                    fg_png_bytes = generated.png_bytes.len();
                    fg_nonzero = generated.non_zero_pixels;
                }
                assert_eq!(
                    std::fs::read_dir(&staging_dir).unwrap().count(),
                    0,
                    "vision.foreground/1 実行後に staging/ml-* が残っています"
                );
                fg_runs.push(json!({
                    "wall_ms": wall_ms,
                    "child_ms": generated.elapsed_ms,
                }));
            }

            let mut person_runs = Vec::new();
            for _ in 0..2usize {
                let req = MlMaskRequest {
                    generator: MlGenerator::Person,
                    color_space: MlColorSpace::Srgb,
                    width: w,
                    height: h,
                    rgba_premultiplied: rgba_template.clone(),
                    staging_dir: staging_dir.clone(),
                };
                let start = std::time::Instant::now();
                let outcome = provider.generate_mask(req, &NoMonitor).unwrap();
                let wall_ms = start.elapsed().as_secs_f64() * 1000.0;
                assert_eq!(
                    std::fs::read_dir(&staging_dir).unwrap().count(),
                    0,
                    "vision.person/1 実行後に staging/ml-* が残っています"
                );
                let (status, child_ms) = match outcome {
                    MlMaskOutcome::Generated(g) => ("generated", Some(g.elapsed_ms)),
                    MlMaskOutcome::Empty => ("empty", None),
                };
                person_runs.push(json!({
                    "status": status,
                    "wall_ms": wall_ms,
                    "child_ms": child_ms,
                }));
            }
            drop(rgba_template);
            assert!(!provider.is_busy());
            assert_eq!(rt.budget().used().unwrap(), 0);
            println!(
                "{RESULT_MARK}{}",
                json!({
                    "os_version": os_version,
                    "compute_device": compute_device,
                    "fg_png_bytes": fg_png_bytes,
                    "fg_nonzero": fg_nonzero,
                    "fg_runs": fg_runs,
                    "person_runs": person_runs,
                    "staging_leftovers": std::fs::read_dir(&staging_dir).unwrap().count(),
                    "used_after": rt.budget().used().unwrap(),
                    "seconds": t0.elapsed().as_secs_f64(),
                })
            );
        }
        other => panic!("unknown stage: {other}"),
    }
}

/// M26 段 5（NFR-17・E94）：24MP 写真（6000×4000）＋固定 ML `Gray8` マスク＋差し替え背景の
/// 通し保存・レイヤーエディタ・狭予算 128 MiB 拒否および Apple Vision `--kura-ml-worker` 実機 24MP 推論の
/// レイテンシ・子プロセス終了後 OS メモリ返却を `/usr/bin/time -l` で実測する。
/// `MallocSpaceEfficient=1 cargo test --release -p kura-devtools mem_smoke::tests::photo_24mp_m26_ml_subject_stays_within_budget -- --ignored --nocapture`
pub(super) fn photo_24mp_m26_ml_subject_stays_within_budget() {
    const GIB: u64 = 1 << 30;
    let dir = tempfile::tempdir().unwrap();
    let codecs = CodecSet::pinned();

    // 24MP 入力 3 点を用意（主写真 JPEG・ML 固定マスク PNG・差し替え背景 JPEG）
    {
        let photo = InputGen::Photo {
            w: 6000,
            h: 4000,
            seed: 56,
        }
        .generate()
        .unwrap();
        let (jpeg, _) = codecs
            .encode_bytes(&photo, "jpeg", &json!({ "quality": 90 }), &NoMonitor)
            .unwrap();
        std::fs::write(dir.path().join("photo_24mp.jpg"), &jpeg).unwrap();
    }
    {
        let (mask_val, _) = crate::bench_edit::ml::synth_ml_subject_mask(6000, 4000).unwrap();
        let (png, _) = codecs
            .encode_bytes(
                &mask_val,
                "png",
                &json!({ "compression": "fast" }),
                &NoMonitor,
            )
            .unwrap();
        std::fs::write(dir.path().join("ml_mask_24mp.png"), &png).unwrap();
    }
    {
        let repl = InputGen::Photo {
            w: 6000,
            h: 4000,
            seed: 57,
        }
        .generate()
        .unwrap();
        let (jpeg, _) = codecs
            .encode_bytes(&repl, "jpeg", &json!({ "quality": 90 }), &NoMonitor)
            .unwrap();
        std::fs::write(dir.path().join("repl_bg_24mp.jpg"), &jpeg).unwrap();
    }

    let exe = std::env::current_exe().unwrap();
    let run = |stage: &str, budget: u64| -> Option<(u64, serde_json::Value)> {
        let out = time_l()
            .arg(&exe)
            .args([
                "--exact",
                "mem_smoke::tests::m26_ml_subject_child",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
                "-q",
            ])
            .env(CASE_ENV, stage)
            .env(FILE_ENV, dir.path())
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
        eprintln!("/usr/bin/time -l が使えないため M26 24MP 実測を見送ります");
        return;
    };

    // 1. 24MP 通し保存（主写真＋固定 ML Gray8 マスク＋差し替え背景 → PNG）
    {
        let (peak, got) = run("full-save", 4 * GIB).unwrap();
        let used = peak.saturating_sub(base);
        let est_peak = got["est_peak"].as_u64().unwrap_or(0);
        let limit = bound(est_peak);
        eprintln!(
            "24MP ML マスク通し保存（主写真＋固定 ML マスク＋差し替え背景→PNG、予算 4 GiB）: 通し {:.1} MiB（基準 {:.1} MiB）・見積 {:.1} MiB・上限 {:.1} MiB・終了後使用 {} B・{:.2} 秒",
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

    // 2. 24MP レイヤーエディタ（レベル 2 編集 4 操作＋100% 等倍ズーム）
    {
        let (peak, got) = run("editor-layered", 4 * GIB).unwrap();
        let used = peak.saturating_sub(base);
        let max_need = got["max_need"].as_u64().unwrap_or(0);
        let limit = bound(max_need);
        eprintln!(
            "24MP ML マスクレイヤーエディタ（レベル 2 編集 4 操作＋等倍ズーム、予算 4 GiB）: 通し {:.1} MiB（基準 {:.1} MiB）・見積最大 {:.1} MiB・上限 {:.1} MiB・終了後使用/予約枠 {}/{} B・{:.2} 秒",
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
        ("tight-save", "24MP ML マスク通し保存 狭予算 128 MiB"),
        (
            "tight-editor",
            "24MP ML マスクレイヤーエディタ 狭予算 128 MiB",
        ),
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

    // 4. Apple Vision `--kura-ml-worker` 実機 24MP 推論（レイテンシ・親プロセス隔離・子終了後 OS 返却）
    #[cfg(target_os = "macos")]
    {
        let (parent_peak, got) = run("vision-worker", 4 * GIB).unwrap();
        let parent_used = parent_peak.saturating_sub(base);

        // 子プロセス単体（`--kura-ml-worker`）の Vision/ANE/Metal ピークも `/usr/bin/time -l` で直接計測
        let worker_bin = ml_worker_devtools_bin().expect("kura-devtools バイナリが必要");
        let single_dir = dir.path().join("single_worker");
        std::fs::create_dir_all(&single_dir).unwrap();
        let in_raw = single_dir.join("in.raw");
        let out_png = single_dir.join("out.png");
        std::fs::write(&in_raw, synth_vision_subject_rgba(6000, 4000)).unwrap();
        let stamp = kura_core::ml_worker::build_stamp();
        let req = kura_core::ml_worker::wire::RequestHead {
            protocol: kura_core::ml_worker::wire::PROTOCOL_VERSION,
            stamp,
            generator: kura_core::ml_worker::MlGenerator::Foreground
                .as_str()
                .into(),
            params: json!({}),
            width: 6000,
            height: 4000,
            color_space: kura_core::ml_worker::MlColorSpace::DisplayP3,
            input_path: in_raw.to_string_lossy().into_owned(),
            output_path: out_png.to_string_lossy().into_owned(),
            deadline_ms: 30_000,
            output_kind: kura_core::ml_worker::wire::MlOutputKind::MaskGray8,
            model_dir: None,
            mask_path: None,
            embedding_dir: None,
        };
        let mut req_bytes = Vec::new();
        kura_core::ml_worker::wire::write_request(&mut req_bytes, &req).unwrap();
        let mut child_cmd = time_l();
        let mut child = child_cmd
            .arg(&worker_bin)
            .arg(kura_core::ml_worker::WORKER_ARG)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        {
            use std::io::Write;
            child.stdin.take().unwrap().write_all(&req_bytes).unwrap();
        }
        let out = child.wait_with_output().unwrap();
        let worker_stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "worker failed: {worker_stderr}");
        let worker_peak: u64 = worker_stderr
            .lines()
            .find(|l| l.contains("peak memory footprint"))
            .and_then(|l| l.split_whitespace().next())
            .and_then(|n| n.parse().ok())
            .unwrap_or(0);
        assert!(out_png.is_file());

        eprintln!(
            "24MP Apple Vision `--kura-ml-worker` 実機計測（{} / {}）:\n  \
             親プロセス増分ピーク {:.1} MiB（基準 {:.1} MiB、Vision 非ロード）・子プロセス単体ピーク {:.1} MiB（終了時に 100% OS 返却）\n  \
             foreground 出力 PNG {} B（非ゼロ {} px）・staging 残留 {} 件・終了後予算 {} B\n  \
             vision.foreground/1: {}\n  \
             vision.person/1: {}",
            got["os_version"].as_str().unwrap_or(""),
            got["compute_device"].as_str().unwrap_or(""),
            mib(parent_used),
            mib(base),
            mib(worker_peak),
            got["fg_png_bytes"].as_u64().unwrap_or(0),
            got["fg_nonzero"].as_u64().unwrap_or(0),
            got["staging_leftovers"].as_u64().unwrap_or(u64::MAX),
            got["used_after"].as_u64().unwrap_or(u64::MAX),
            got["fg_runs"],
            got["person_runs"],
        );
        assert_eq!(got["staging_leftovers"].as_u64(), Some(0));
        assert_eq!(got["used_after"].as_u64(), Some(0));
        assert!(
            parent_used <= 4 * GIB,
            "vision-worker 親ピーク {:.1} MiB > 4 GiB",
            mib(parent_used)
        );
    }
}
