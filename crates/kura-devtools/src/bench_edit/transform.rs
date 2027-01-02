//! `bench edit` の変形 4 操作（M24 段 7。`--group transform`。docs/editing.md §24.7〜§24.8・requirements.md NFR-11・NFR-16）：
//!
//! - NFR-11（合成 24MP 写真 `6000×4000` のレベル 2 プレビュー `1500×1000`、`p95 ≤ 25 ms`）：
//!   1. `photo-transform-free-expand`：単一画像 `image.transform` v1（`expand`/`transparent`/`lanczos3`）射影 4 隅ハンドルドラッグ 1 操作
//!   2. `photo-transform-layers10-top`：10 層レイヤー文書・最上段レイヤー自由変形ハンドルドラッグ（`Edit::SetMultiParams` で `image.transform` と `layer.blend.offset` を同時更新、下層メインチェーンピン保持 `misses <= 2`）
//!   3. `photo-perspective-sliders`：`image.perspective` v1（`sliders`/`crop`/`lanczos3`）垂直・水平ドラッグ 1 操作
//!   4. `photo-perspective-quad`：`image.perspective` v1（`quad`/`lanczos3`）4 点正面化ピン移動 1 操作
//!   5. `photo-warp-3x3`：`image.warp` v1（`3×3` 制御格子・`expand`/`transparent`/`lanczos3`）制御点ドラッグ 1 操作
//!   6. `photo-warp-8x8`：`image.warp` v1（`8×8` 最大制御格子・`keep`/`transparent`/`lanczos3`）制御点ドラッグ 1 操作
//!   7. `photo-liquify-push-chunk`：`image.liquify` v1（`push`・直径 `64px`・16 点チャンク追記、`stats.appended == 1`・レベル 0 フォールバック 0 回）
//!   8. `photo-liquify-twirl-chunk`：`image.liquify` v1（`twirlCw`・直径 `64px`・16 点チャンク追記、`stats.appended == 1`）
//!   9. `photo-liquify-reconstruct-chunk`：`image.liquify` v1（事前 `push` 変位場上での `reconstruct`・直径 `64px`・16 点チャンク追記、`stats.appended == 1`）
//! - NFR-16：全 9 ケースを判定スレッド数のエディタ経路 ⇔ 別エンジン・キャッシュなし一括経路（1・3・16 スレッド＋固定 PNG 1 バイト一致）で照合。

use std::collections::BTreeMap;
use std::sync::Arc;

use kura_engine::Digest;
use kura_engine::doc::{Graph, InputId, InputRole, InputSlot, Node, NodeId, PortRef};
use kura_engine::geom::{FIXED_SCALE, IPoint};
use kura_engine::imaging::warp::TransformCanvas;
use kura_engine::ops::image::liquify::{LiquifyStroke, LiquifyTool};
use kura_engine::ops::image::transform::{TransformParams, output_bounds_exact};
use kura_engine::paint::FixedPointList;
use kura_engine::render::cache::FingerprintedInput;
use kura_engine::render::delta::OutputChange;
use kura_engine::session::{CommitMode, Edit, NodeParamUpdate};
use kura_engine::testgen::InputGen;
use kura_engine::value::PixelFormat;
use kura_engine::{EngineError, Value};
use kura_test_support::testing::bench::cases::{EditFn, PHOTO_LEVEL};
use kura_test_support::testing::bench::path::{Step, single_input};
use kura_test_support::testing::bench::{PHOTO_FALLBACK, measure};
use serde_json::{Value as J, json};

use super::editor::{Editor, check_paths};
use super::report::Record;
use super::{Ctx, clock, load1};

const MIB: f64 = (1u64 << 20) as f64;

fn expand_origin_for_corners(w: u32, h: u32, corners: &[[f64; 2]; 4]) -> (i64, i64) {
    let p = TransformParams {
        corners: *corners,
        canvas: TransformCanvas::Expand,
        ..TransformParams::default()
    };
    let (x0, y0, _, _) = output_bounds_exact(&p, u64::from(w), u64::from(h));
    (x0, y0)
}

fn at(case: &str) -> impl Fn(EngineError) -> String + '_ {
    move |e| format!("{case}: {e}")
}

fn push_node(
    g: &mut Graph,
    op: &str,
    v: u16,
    params: J,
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

fn set(node: NodeId, key: &'static str, f: impl Fn(usize) -> J + Send + Sync + 'static) -> EditFn {
    Arc::new(move |i| Edit::SetParam {
        node,
        key: key.into(),
        value: f(i),
    })
}

/// 射影 4 隅ハンドルドラッグ 1 操作の正規化四角形（初期値 `step=0` と一度も交差せず、`step >= 1` が `step % 80 == 0` でも初期値へ折り返さない）。
fn free_transform_corners(step: usize) -> [[f64; 2]; 4] {
    let k = if step == 0 {
        0.0
    } else {
        (1 + (step - 1) % 79) as f64
    };
    let dx = 0.0018 * k;
    let dy = 0.0013 * k;
    let skew = 0.0011 * k;
    [
        [-0.03 - dx, 0.02 + dy],
        [1.02 + dx, -0.02 - dy * 0.5 + skew],
        [0.98 + dx * 0.8, 1.03 + dy],
        [0.01 - dx * 0.6 + skew, 0.99 - dy * 0.4],
    ]
}

/// 遠近の補正 `quad` 4 点ピン移動 1 操作分（厳密凸・`[-1.0, 2.0]` 内・`step >= 1` が初期値へ折り返さない）。
fn perspective_quad(step: usize) -> [[f64; 2]; 4] {
    let k = if step == 0 {
        0.0
    } else {
        (1 + (step - 1) % 79) as f64
    };
    let inset = 0.0012 * k;
    let shift = 0.0008 * k;
    [
        [0.06 + inset, 0.04 + shift],
        [0.94 - inset * 0.8, 0.05 + shift * 0.5],
        [0.97 - inset * 0.4, 0.95 - shift],
        [0.03 + inset * 0.5, 0.96 - shift * 0.6],
    ]
}

/// 制御格子 `cols × rows` の一様格子を生成し、中央・周辺制御点を `step` で一意に変位させる（`step >= 1` で初期値へ折り返さない）。
fn warp_grid_points(cols: u32, rows: u32, step: usize) -> Vec<[f64; 2]> {
    let nc = (cols + 1) as usize;
    let nr = (rows + 1) as usize;
    let mut pts = Vec::with_capacity(nc * nr);
    let k = if step == 0 {
        0.0
    } else {
        (1 + (step - 1) % 79) as f64
    };
    let amp = 0.04 + 0.0012 * k;
    for r in 0..nr {
        let v = (r as f64) / f64::from(rows);
        for c in 0..nc {
            let u = (c as f64) / f64::from(cols);
            let du = if c > 0 && c < nc - 1 {
                amp * (0.5 - v) * (if (c + r) % 2 == 0 { 1.0 } else { -0.7 })
            } else {
                0.0
            };
            let dv = if r > 0 && r < nr - 1 {
                amp * (u - 0.5) * (if r % 2 == 1 { 1.0 } else { -0.8 })
            } else {
                0.0
            };
            pts.push([u + du, v + dv]);
        }
    }
    pts
}

/// ゆがみ 16 点チャンク 1 本を生成する（`--quick` 小画像と 24MP の両方で確実に画像内へ収める）。
fn liquify_chunk(
    w: u32,
    h: u32,
    tool: LiquifyTool,
    step: usize,
    size: u16,
    strength: u8,
) -> LiquifyStroke {
    let wf = f64::from(w.max(32));
    let hf = f64::from(h.max(32));
    let span_x = (wf * 0.14).max(12.0);
    let row = (step % 8) as f64;
    let col = ((step / 8) % 6) as f64;
    let x0 = wf * 0.18 + col * (wf * 0.10) + (step as f64) * 1.5;
    let y0 = hf * 0.22 + row * (hf * 0.075);
    let mut pts = Vec::with_capacity(16);
    for k in 0..16 {
        let t = (k as f64) / 15.0;
        let x = (x0 + t * span_x).clamp(8.0, wf - 8.0);
        let y = (y0 + (t * 2.0 - 1.0) * (hf * 0.025)).clamp(8.0, hf - 8.0);
        pts.push(IPoint {
            x: (x * (FIXED_SCALE as f64)).round() as i64,
            y: (y * (FIXED_SCALE as f64)).round() as i64,
        });
    }
    LiquifyStroke {
        tool,
        size,
        hardness: 50,
        strength,
        spacing: 15,
        points: FixedPointList(pts),
        carry_rem: 0,
        skip_first: false,
        prev_dab: None,
    }
}

/// `reconstruct` が編集操作ごとに必ず非ゼロ変位を削れるよう、走査領域全体を事前変位させるシード `push` 列を生成する。
fn liquify_reconstruct_seed_strokes(w: u32, h: u32, size: u16) -> Vec<LiquifyStroke> {
    let wf = f64::from(w.max(32));
    let hf = f64::from(h.max(32));
    let mut strokes = Vec::with_capacity(8);
    for row in 0..8 {
        let y = (hf * 0.22 + (row as f64) * (hf * 0.075)).clamp(8.0, hf - 8.0);
        let mut pts = Vec::with_capacity(16);
        for k in 0..16 {
            let t = (k as f64) / 15.0;
            let x = (wf * 0.14 + t * (wf * 0.72)).clamp(8.0, wf - 8.0);
            pts.push(IPoint {
                x: (x * (FIXED_SCALE as f64)).round() as i64,
                y: ((y + if k % 2 == 0 { -6.0 } else { 6.0 }).clamp(8.0, hf - 8.0)
                    * (FIXED_SCALE as f64))
                    .round() as i64,
            });
        }
        strokes.push(LiquifyStroke {
            tool: LiquifyTool::Push,
            size: size.saturating_mul(2).min(512),
            hardness: 70,
            strength: 95,
            spacing: 15,
            points: FixedPointList(pts),
            carry_rem: 0,
            skip_first: false,
            prev_dab: None,
        });
    }
    strokes
}

/// 10 層レイヤー文書（主入力 24MP 背景＋固定素材 PNG 9 層、最上段レイヤーブランチに `image.transform(expand)`）を組む。
struct LayeredTransformDoc {
    graph: Graph,
    top_transform: NodeId,
    top_blend: NodeId,
    base_offset: IPoint,
    fixed_w: u32,
    fixed_h: u32,
}

fn build_layers10_top_transform_doc(w: u32, h: u32, fixed_hash: Digest) -> LayeredTransformDoc {
    let mut g = Graph::new_single();
    let fixed_id = InputId(1);
    g.inputs.push(InputSlot {
        id: fixed_id,
        role: InputRole::Fixed { hash: fixed_hash },
        decode: Default::default(),
    });
    let fixed_w = (w / 4).max(16);
    let fixed_h = (h / 4).max(16);
    let mut spine = PortRef::Input { id: InputId(0) };

    // 下位 8 層（背景 1＋下位 8＝下層 9 層、通常／乗算／スクリーン合成で背景上へ配置）
    for i in 0..8 {
        let ox = ((i64::from(w) / 12) * (i as i64 + 1)).min(i64::from(w).saturating_sub(8));
        let oy = ((i64::from(h) / 14) * ((i % 5) as i64 + 1)).min(i64::from(h).saturating_sub(8));
        let blend = push_node(
            &mut g,
            "layer.blend",
            2,
            json!({
                "mode": if i % 3 == 0 { "multiply" } else if i % 3 == 1 { "screen" } else { "normal" },
                "opacity": 0.72,
                "offset": { "x": ox, "y": oy },
                "composite": "over"
            }),
            vec![spine, PortRef::Input { id: fixed_id }],
            10 + i as u64,
        );
        spine = PortRef::Node { id: blend };
    }

    // 最上段（10 層目）：固定素材 → image.transform(expand) → layer.blend(v=2)
    let base_offset = IPoint {
        x: i64::from(w / 4),
        y: i64::from(h / 4),
    };
    let init_corners = free_transform_corners(0);
    let (init_x0, init_y0) = expand_origin_for_corners(fixed_w, fixed_h, &init_corners);
    let top_transform = push_node(
        &mut g,
        "image.transform",
        1,
        json!({
            "corners": init_corners,
            "canvas": "expand",
            "outside": "transparent",
            "filter": "lanczos3"
        }),
        vec![PortRef::Input { id: fixed_id }],
        100,
    );
    let top_blend = push_node(
        &mut g,
        "layer.blend",
        2,
        json!({
            "mode": "normal",
            "opacity": 0.9,
            "offset": {
                "x": base_offset.x + init_x0,
                "y": base_offset.y + init_y0
            },
            "composite": "over"
        }),
        vec![spine, PortRef::Node { id: top_transform }],
        101,
    );
    g.outputs[0].from = PortRef::Node { id: top_blend };

    LayeredTransformDoc {
        graph: g,
        top_transform,
        top_blend,
        base_offset,
        fixed_w,
        fixed_h,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StepKind {
    Preview,
    CommitStep,
}

struct TransformCase {
    case: &'static str,
    item: &'static str,
    graph: Graph,
    extra_fixed: Option<(Value, Digest)>,
    focus: NodeId,
    edit: EditFn,
    step_kind: StepKind,
    note: &'static str,
    expect_max_misses: Option<usize>,
    expect_appended: bool,
}

fn build_cases(w: u32, h: u32) -> Result<Vec<TransformCase>, String> {
    let fixed_w = (w / 4).max(16);
    let fixed_h = (h / 4).max(16);
    let fixed_val = InputGen::Noise {
        w: fixed_w,
        h: fixed_h,
        fmt: PixelFormat::Rgba8,
        seed: 2401,
    }
    .generate()
    .map_err(|e| e.to_string())?;
    let fixed_hash = Digest(*blake3::hash(b"m24-bench-fixed-layer").as_bytes());
    let in0 = PortRef::Input { id: InputId(0) };

    // 1. 単一画像 自由変形（expand）
    let mut g_free = Graph::new_single();
    let n_free = push_node(
        &mut g_free,
        "image.transform",
        1,
        json!({
            "corners": free_transform_corners(0),
            "canvas": "expand",
            "outside": "transparent",
            "filter": "lanczos3"
        }),
        vec![in0],
        1,
    );
    g_free.outputs[0].from = PortRef::Node { id: n_free };

    // 2. 10 層レイヤー最上段 自由変形（SetMultiParams で corners + layer.blend.offset 同時更新）
    let l10 = build_layers10_top_transform_doc(w, h, fixed_hash);
    let l10_tx = l10.top_transform;
    let l10_bl = l10.top_blend;
    let l10_base = l10.base_offset;
    let l10_fw = l10.fixed_w;
    let l10_fh = l10.fixed_h;
    let l10_edit: EditFn = Arc::new(move |i| {
        let corners = free_transform_corners(i + 1);
        let (x0, y0) = expand_origin_for_corners(l10_fw, l10_fh, &corners);
        Edit::SetMultiParams {
            updates: vec![
                NodeParamUpdate {
                    node: l10_tx,
                    key: "corners".into(),
                    value: json!(corners),
                },
                NodeParamUpdate {
                    node: l10_bl,
                    key: "offset".into(),
                    value: json!({
                        "x": l10_base.x + x0,
                        "y": l10_base.y + y0
                    }),
                },
            ],
        }
    });

    // 3. 遠近の補正 sliders（垂直・水平＋自動 crop）
    let mut g_persp_s = Graph::new_single();
    let n_persp_s = push_node(
        &mut g_persp_s,
        "image.perspective",
        1,
        json!({
            "mode": "sliders",
            "vertical": 4.0,
            "horizontal": -3.0,
            "aspect": 0.0,
            "quad": [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
            "canvas": "crop",
            "filter": "lanczos3"
        }),
        vec![in0],
        2,
    );
    g_persp_s.outputs[0].from = PortRef::Node { id: n_persp_s };
    let persp_s_edit: EditFn = Arc::new(move |i| {
        let k = (i % 80) as f64 + 1.0;
        Edit::SetMultiParams {
            updates: vec![
                NodeParamUpdate {
                    node: n_persp_s,
                    key: "vertical".into(),
                    value: json!(5.0 + 0.45 * k),
                },
                NodeParamUpdate {
                    node: n_persp_s,
                    key: "horizontal".into(),
                    value: json!(-4.0 - 0.35 * k),
                },
            ],
        }
    });

    // 4. 遠近の補正 quad（4 点正面化）
    let mut g_persp_q = Graph::new_single();
    let n_persp_q = push_node(
        &mut g_persp_q,
        "image.perspective",
        1,
        json!({
            "mode": "quad",
            "vertical": 0.0,
            "horizontal": 0.0,
            "aspect": 0.0,
            "quad": perspective_quad(0),
            "canvas": "crop",
            "filter": "lanczos3"
        }),
        vec![in0],
        3,
    );
    g_persp_q.outputs[0].from = PortRef::Node { id: n_persp_q };

    // 5. ワープ 3×3（expand）
    let mut g_warp3 = Graph::new_single();
    let n_warp3 = push_node(
        &mut g_warp3,
        "image.warp",
        1,
        json!({
            "cols": 3,
            "rows": 3,
            "points": warp_grid_points(3, 3, 0),
            "canvas": "expand",
            "outside": "transparent",
            "filter": "lanczos3"
        }),
        vec![in0],
        4,
    );
    g_warp3.outputs[0].from = PortRef::Node { id: n_warp3 };

    // 6. ワープ 8×8 最大格子（keep）
    let mut g_warp8 = Graph::new_single();
    let n_warp8 = push_node(
        &mut g_warp8,
        "image.warp",
        1,
        json!({
            "cols": 8,
            "rows": 8,
            "points": warp_grid_points(8, 8, 0),
            "canvas": "keep",
            "outside": "transparent",
            "filter": "lanczos3"
        }),
        vec![in0],
        5,
    );
    g_warp8.outputs[0].from = PortRef::Node { id: n_warp8 };

    // ゆがみブラシ直径：24MP では 64px（要件指定）、--quick 小寸では 16px
    let liq_size: u16 = if w >= 1000 { 64 } else { 16 };

    // 7. ゆがみ push 16 点チャンク追記（初期 1 ストロークあり → 全計測対象の編集操作が apply_appended_with_inputs）
    let mut g_liq_push = Graph::new_single();
    let seed_push = liquify_chunk(w, h, LiquifyTool::Push, 0, liq_size, 75);
    let n_liq_push = push_node(
        &mut g_liq_push,
        "image.liquify",
        1,
        json!({
            "strokes": [seed_push],
            "filter": "lanczos3",
            "edge": "clamp"
        }),
        vec![in0],
        6,
    );
    g_liq_push.outputs[0].from = PortRef::Node { id: n_liq_push };

    // 8. ゆがみ twirlCw 16 点チャンク追記
    let mut g_liq_twirl = Graph::new_single();
    let seed_twirl = liquify_chunk(w, h, LiquifyTool::TwirlCw, 0, liq_size, 75);
    let n_liq_twirl = push_node(
        &mut g_liq_twirl,
        "image.liquify",
        1,
        json!({
            "strokes": [seed_twirl],
            "filter": "lanczos3",
            "edge": "clamp"
        }),
        vec![in0],
        7,
    );
    g_liq_twirl.outputs[0].from = PortRef::Node { id: n_liq_twirl };

    // 9. ゆがみ reconstruct 16 点チャンク追記（事前変位場あり）
    let mut g_liq_rec = Graph::new_single();
    let seed_rec = liquify_reconstruct_seed_strokes(w, h, liq_size);
    let n_liq_rec = push_node(
        &mut g_liq_rec,
        "image.liquify",
        1,
        json!({
            "strokes": seed_rec,
            "filter": "lanczos3",
            "edge": "clamp"
        }),
        vec![in0],
        8,
    );
    g_liq_rec.outputs[0].from = PortRef::Node { id: n_liq_rec };

    Ok(vec![
        TransformCase {
            case: "photo-transform-free-expand",
            item: "自由変形（image.transform expand・Lanczos3）射影ハンドル 1 操作",
            graph: g_free,
            extra_fixed: None,
            focus: n_free,
            edit: set(n_free, "corners", |i| json!(free_transform_corners(i + 1))),
            step_kind: StepKind::Preview,
            note: "レベル 2 Preview::Scaled（1500×1000）・線形光ホモグラフィ",
            expect_max_misses: Some(1),
            expect_appended: false,
        },
        TransformCase {
            case: "photo-transform-layers10-top",
            item: "10 層レイヤー最上段の自由変形（SetMultiParams＋offset 同時更新）1 操作",
            graph: l10.graph,
            extra_fixed: Some((fixed_val, fixed_hash)),
            focus: l10.top_blend,
            edit: l10_edit,
            step_kind: StepKind::Preview,
            note: "下層 9 層メインチェーンキャッシュピン保持（misses <= 2）・expand 基準オフセット同期",
            expect_max_misses: Some(2),
            expect_appended: false,
        },
        TransformCase {
            case: "photo-perspective-sliders",
            item: "遠近の補正（image.perspective sliders・自動 crop）垂直／水平 1 操作",
            graph: g_persp_s,
            extra_fixed: None,
            focus: n_persp_s,
            edit: persp_s_edit,
            step_kind: StepKind::Preview,
            note: "レベル 2 Preview::Scaled・最大内接矩形自動 crop",
            expect_max_misses: Some(1),
            expect_appended: false,
        },
        TransformCase {
            case: "photo-perspective-quad",
            item: "遠近の補正（image.perspective quad・4 点正面化）ピン移動 1 操作",
            graph: g_persp_q,
            extra_fixed: None,
            focus: n_persp_q,
            edit: set(n_persp_q, "quad", |i| json!(perspective_quad(i + 1))),
            step_kind: StepKind::Preview,
            note: "レベル 2 Preview::Scaled・4 点正面化ホモグラフィ",
            expect_max_misses: Some(1),
            expect_appended: false,
        },
        TransformCase {
            case: "photo-warp-3x3",
            item: "ワープ（image.warp 3×3 制御格子・expand）制御点ドラッグ 1 操作",
            graph: g_warp3,
            extra_fixed: None,
            focus: n_warp3,
            edit: set(n_warp3, "points", |i| json!(warp_grid_points(3, 3, i + 1))),
            step_kind: StepKind::Preview,
            note: "レベル 2 Preview::Scaled・双 3 次 Bézier 凸包＋32 分割三角メッシュ逆写像",
            expect_max_misses: Some(1),
            expect_appended: false,
        },
        TransformCase {
            case: "photo-warp-8x8",
            item: "ワープ（image.warp 8×8 最大格子・keep）制御点ドラッグ 1 操作",
            graph: g_warp8,
            extra_fixed: None,
            focus: n_warp8,
            edit: set(n_warp8, "points", |i| json!(warp_grid_points(8, 8, i + 1))),
            step_kind: StepKind::Preview,
            note: "レベル 2 Preview::Scaled・最大 8×8 格子 64 セル",
            expect_max_misses: Some(1),
            expect_appended: false,
        },
        TransformCase {
            case: "photo-liquify-push-chunk",
            item: "ゆがみ（image.liquify push 64px・16 点チャンク AppendItems）1 操作",
            graph: g_liq_push,
            extra_fixed: None,
            focus: n_liq_push,
            edit: Arc::new(move |i| Edit::AppendItems {
                node: n_liq_push,
                field: "strokes".into(),
                items: vec![
                    serde_json::to_value(liquify_chunk(
                        w,
                        h,
                        LiquifyTool::Push,
                        i + 1,
                        liq_size,
                        75,
                    ))
                    .unwrap_or_else(|_| json!({})),
                ],
            }),
            step_kind: StepKind::CommitStep,
            note: "レベル 2 Preview::Scaled・SparseDispField OpState 差分 apply_appended_with_inputs",
            expect_max_misses: Some(1),
            expect_appended: true,
        },
        TransformCase {
            case: "photo-liquify-twirl-chunk",
            item: "ゆがみ（image.liquify twirlCw 64px・16 点チャンク AppendItems）1 操作",
            graph: g_liq_twirl,
            extra_fixed: None,
            focus: n_liq_twirl,
            edit: Arc::new(move |i| Edit::AppendItems {
                node: n_liq_twirl,
                field: "strokes".into(),
                items: vec![
                    serde_json::to_value(liquify_chunk(
                        w,
                        h,
                        LiquifyTool::TwirlCw,
                        i + 1,
                        liq_size,
                        75,
                    ))
                    .unwrap_or_else(|_| json!({})),
                ],
            }),
            step_kind: StepKind::CommitStep,
            note: "レベル 2 Preview::Scaled・渦回転 SparseDispField 差分追記",
            expect_max_misses: Some(1),
            expect_appended: true,
        },
        TransformCase {
            case: "photo-liquify-reconstruct-chunk",
            item: "ゆがみ（image.liquify reconstruct 64px・16 点チャンク AppendItems）1 操作",
            graph: g_liq_rec,
            extra_fixed: None,
            focus: n_liq_rec,
            edit: Arc::new(move |i| Edit::AppendItems {
                node: n_liq_rec,
                field: "strokes".into(),
                items: vec![
                    serde_json::to_value(liquify_chunk(
                        w,
                        h,
                        LiquifyTool::Reconstruct,
                        i + 1,
                        liq_size,
                        85,
                    ))
                    .unwrap_or_else(|_| json!({})),
                ],
            }),
            step_kind: StepKind::CommitStep,
            note: "レベル 2 Preview::Scaled・変位減衰＋全 0 タイル None 再圧縮",
            expect_max_misses: Some(1),
            expect_appended: true,
        },
    ])
}

fn open_editor_for_case<'r>(
    rt: &'r kura_core::edit::EngineRuntime,
    photo_val: &Value,
    photo_source: Digest,
    tc: &TransformCase,
) -> Result<Editor<'r>, EngineError> {
    let mut inputs: BTreeMap<InputId, FingerprintedInput> =
        single_input(photo_val.clone(), photo_source)?;
    if let Some((fval, fhash)) = &tc.extra_fixed {
        inputs.insert(InputId(1), FingerprintedInput::new(fval.clone(), *fhash)?);
    }
    Editor::open_multi(rt, &tc.graph, inputs, tc.focus, PHOTO_LEVEL)
}

/// 入口：選んだ NFR（11・16）に応じて M24 変形 4 系統の 24MP レベル 2 プレビューと NFR-16 決定性を測る。
pub(super) fn bench(ctx: &mut Ctx, check: bool) -> Result<(), String> {
    let timed = ctx.wants(11);
    if !timed && !check {
        return Ok(());
    }
    let photo = ctx.photo()?.clone();
    let photo_note = if photo.suffix.is_empty() {
        String::new()
    } else {
        photo.label.clone()
    };
    let (w, h) = match &photo.value {
        Value::Image(im) => (im.px.width(), im.px.height()),
        _ => return Err("写真が画像ではありません".into()),
    };
    let source = Digest([0x24; 32]);
    let cases = build_cases(w, h)?;
    let threads_list = if timed {
        ctx.preview_set()
    } else {
        vec![ctx.opts.preview_threads]
    };

    for threads in threads_list {
        let rt = ctx.runtime(threads)?;
        let judged = threads == ctx.opts.preview_threads;
        for tc in &cases {
            let level = PHOTO_LEVEL;
            let item = format!("{}（レベル {level}）", tc.item);
            let case_name = format!("{}{}", tc.case, photo.suffix);
            let mut editor =
                open_editor_for_case(&rt, &photo.value, source, tc).map_err(at(tc.case))?;
            let load = load1();
            let (warmup, n) = if timed {
                (ctx.sizes.edit_warmup, ctx.sizes.edit_n)
            } else {
                (0, 1)
            };
            let c = clock();
            let mut levels = Vec::new();
            let mut max_misses = 0u64;
            let mut min_appended = u64::MAX;
            let mut appended_runs = 0usize;
            let mut last_changed_tiles = 0usize;

            let stats = measure(&c, warmup, n, |i| {
                let edit = (tc.edit)(i);
                let step = match tc.step_kind {
                    StepKind::Preview => Step::Preview(edit),
                    StepKind::CommitStep => Step::Commit(edit, CommitMode::Step),
                };
                let r = editor.step(step, level)?;
                levels.push(r.level);
                if i >= warmup {
                    max_misses = max_misses.max(r.rendered.stats.misses);
                    if tc.expect_appended {
                        min_appended = min_appended.min(r.rendered.stats.appended);
                        appended_runs += 1;
                    }
                    last_changed_tiles = match &r.rendered.changed {
                        OutputChange::All => usize::MAX,
                        OutputChange::Tiles(map) => map.values().map(|t| t.count()).sum(),
                        OutputChange::Samples(_) => 0,
                    };
                }
                Ok(r)
            })
            .map_err(at(tc.case))?;

            let fallback = levels.iter().any(|l| *l != level);
            if !fallback
                && let Some(limit) = tc.expect_max_misses
                && max_misses > limit as u64
            {
                return Err(format!(
                    "{}: キャッシュミス回数が期待上限を超えました (max_misses={max_misses} > {limit})",
                    tc.case
                ));
            }
            if tc.expect_appended && (fallback || appended_runs == 0 || min_appended == 0) {
                return Err(format!(
                    "{}: ゆがみ差分追記経路が効いていません (fallback={fallback}, min_appended={min_appended})",
                    tc.case
                ));
            }

            if timed {
                let mut rec = Record::timed(
                    ctx.run, 11, "preview", &case_name, &item, threads, stats, judged, load,
                )
                .with_note(tc.note)
                .with_note(&photo_note);
                rec.stage = levels.last().copied();
                if fallback {
                    rec = rec.with_note(PHOTO_FALLBACK).into_reference();
                }
                rec.extra = json!({
                    "level": if fallback { 0 } else { level },
                    "max_misses": max_misses,
                    "min_appended": if tc.expect_appended { Some(min_appended) } else { None },
                    "changed_tiles": last_changed_tiles,
                    "cache_mib": editor.ed.cache().bytes() as f64 / MIB,
                    "pinned_mib": editor.ed.cache().pinned_bytes() as f64 / MIB,
                });
                ctx.push(rec);
            }

            if check && judged {
                check_paths(ctx, &mut editor, &case_name, &item, threads)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use kura_engine::NoMonitor;
    use kura_engine::render::Engine;

    use super::super::{run, runtime};
    use super::*;

    /// M24 段 7：全 9 変形ベンチマークケースの空振り 0 件（初期出力・全スイープ出力がすべて一意）・
    /// 10 層最上段のメインチェーンキャッシュピン（`misses <= 2`）・ゆがみ 3 種の `stats.appended == 1` を常時強制する。
    #[test]
    fn transform_bench_cases_are_unique_and_hit_fast_paths() {
        let w = 240u32;
        let h = 160u32;
        let photo = InputGen::Photo { w, h, seed: 2400 }.generate().unwrap();
        let source = Digest([0x24; 32]);
        let rt = runtime(2, 2, Some(256 << 20)).unwrap();
        let cases = build_cases(w, h).unwrap();
        assert_eq!(cases.len(), 9);

        let hash_view = |pv: &kura_engine::render::region::PartialValue| -> [u8; 32] {
            let rect = pv.frame_rect(0).unwrap();
            let mut h = blake3::Hasher::new();
            h.update(&rect.w.to_le_bytes());
            h.update(&rect.h.to_le_bytes());
            let valid = pv.valid(0).unwrap();
            for (tx, ty) in valid.iter() {
                h.update(&tx.to_le_bytes());
                h.update(&ty.to_le_bytes());
                h.update(pv.tile(0, tx, ty).unwrap());
            }
            *h.finalize().as_bytes()
        };

        let sweep_steps = 12usize;
        for tc in &cases {
            let mut editor = open_editor_for_case(&rt, &photo, source, tc).unwrap();
            let init_view = editor.render(PHOTO_LEVEL).unwrap();
            let mut seen = BTreeSet::new();
            seen.insert(hash_view(init_view.rendered.view.value()));

            for i in 0..sweep_steps {
                let edit = (tc.edit)(i);
                let step = match tc.step_kind {
                    StepKind::Preview => Step::Preview(edit),
                    StepKind::CommitStep => Step::Commit(edit, CommitMode::Step),
                };
                let r = editor.step(step, PHOTO_LEVEL).unwrap();
                assert_eq!(
                    r.level, PHOTO_LEVEL,
                    "{}: レベル {PHOTO_LEVEL} がフォールバックしました (level={})",
                    tc.case, r.level
                );
                if let Some(limit) = tc.expect_max_misses {
                    assert!(
                        r.rendered.stats.misses <= limit as u64,
                        "{}: misses={} > {limit} (step={i})",
                        tc.case,
                        r.rendered.stats.misses
                    );
                }
                if tc.expect_appended {
                    assert_eq!(
                        r.rendered.stats.appended, 1,
                        "{}: step={i} で差分追記経路を通っていません",
                        tc.case
                    );
                }
                let view_hash = hash_view(r.rendered.view.value());
                assert!(
                    seen.insert(view_hash),
                    "{}: step={i} が初期値または既存ステップと同一画素（空振り）です",
                    tc.case
                );
            }

            // 最終文書の一括 1T ⇔ エディタ等倍 1 ビット一致
            let ed_full = rt
                .preview(|e| editor.ed.render(e, true, &NoMonitor))
                .unwrap();
            let doc_json = editor.ed.document().unwrap();
            let fresh = Engine::new().unwrap();
            let bulk = kura_test_support::testing::bench::path::bulk_render(
                &fresh,
                &doc_json,
                &kura_test_support::testing::bench::path::plain_inputs(editor.ed.inputs()),
                &NoMonitor,
            )
            .unwrap();
            assert_eq!(
                ed_full.outputs[0].digest,
                Some(bulk.outputs[0].digest),
                "{}: エディタ等倍とキャッシュなし一括が不一致です",
                tc.case
            );
        }
    }

    /// `--quick --only 11,16 --group transform` が debug でも通り、全 9 ケースの NFR-11・NFR-16 が記録される。
    #[test]
    fn quick_m24_transform_bench_runs() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("m24.json");
        let args: Vec<String> = [
            "--quick",
            "--only",
            "11,16",
            "--group",
            "transform",
            "--json",
            &out.display().to_string(),
        ]
        .into_iter()
        .map(String::from)
        .collect();
        run(&args).unwrap();
        let j: J = serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
        let records = j["records"].as_array().unwrap();
        for case in [
            "photo-transform-free-expand",
            "photo-transform-layers10-top",
            "photo-perspective-sliders",
            "photo-perspective-quad",
            "photo-warp-3x3",
            "photo-warp-8x8",
            "photo-liquify-push-chunk",
            "photo-liquify-twirl-chunk",
            "photo-liquify-reconstruct-chunk",
        ] {
            assert!(
                records.iter().any(|r| r["nfr"] == 11 && r["case"] == case),
                "NFR-11 の記録 {case} がありません"
            );
            assert!(
                records
                    .iter()
                    .any(|r| r["nfr"] == 16 && r["case"] == case && r["verdict"] == "pass"),
                "NFR-16 の pass 記録 {case} がありません"
            );
        }
    }
}
