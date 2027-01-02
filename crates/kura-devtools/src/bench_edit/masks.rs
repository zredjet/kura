//! `bench edit` の選択範囲とマスク（M21 段 7。docs/editing.md §21.7〜§21.8・requirements.md NFR-11・NFR-16）：
//!
//! - NFR-11（24MP 写真のレベル 2 プレビュー、1500×1000。p95 ≤ 25 ms）：
//!   1. 選択の編集操作（7 種すべて＋整え）：
//!      - `photo-mask-rect`：`mask.shape(kind = "rect")` の矩形ドラッグスイープ
//!      - `photo-mask-ellipse`：`mask.shape(kind = "ellipse")` の楕円ドラッグスイープ
//!      - `photo-mask-path`：`mask.shape(kind = "path")` の 64 頂点投げ縄／多角形スイープ
//!      - `photo-mask-wand-contiguous`：`mask.wand(contiguous = true)`（`Preview::FullOnly` 等倍 BFS＋`Downscale` ゼロタイル短絡）
//!      - `photo-mask-wand-global`：`mask.wand(contiguous = false)`（`Preview::Scaled`）
//!      - `photo-mask-color-range`：`mask.color_range` の許容差スイープ
//!      - `photo-mask-paint`：`mask.shape(kind = "empty") → mask.paint` への 1 ストローク `AppendItems` 追記
//!      - `photo-mask-refine`：`mask.shape(ellipse) → mask.refine` の `morph`＋`feather` 併用スイープ
//!   2. マスク付き調整ダイヤモンド `adjust.tone → layer.blend(spine, adjust.curves(spine), mask.refine(mask.shape(ellipse, spine)))`：
//!      - `photo-masked-adjust-drag`：調整本体 `adjust.curves` の 1 回のドラッグ（`misses = 2`・マスクブランチ再計算 0 回）
//!      - `photo-masked-refine-drag`：末尾 `mask.refine` の `feather` ドラッグ（`morph = 12` 固定併用、`misses = 2`）
//!      - `photo-masked-upstream-drag`：上流 `adjust.tone` の 1 回のドラッグ（`Reach::Empty` 形指紋によりマスクブランチ 100% キャッシュヒット、`misses = 3`）
//!
//!   ※すべてのスイープは初期パラメータと一度も交差せず、40 回すべて互いに異なる値（または新規追記ストローク）にする。
//! - 参考記録（24MP 等倍保存 JPEG q90）：
//!   - `photo-save-masked-diamond-fill`：マスク付き調整ダイヤモンド＋`mask.fill` 構成の等倍保存時間と増分（記録のみ）。
//! - NFR-16：判定スレッド数で主要マスク・マスク付き調整・`mask.fill`・`mask.erase` ケースを別エンジン（キャッシュなし 1・3・16 スレッド）と照合。

use kura_engine::Digest;
use kura_engine::doc::{Graph, InputId, Node, NodeId, PortRef};
use kura_engine::geom::IPoint;
use kura_engine::ops::mask::paint::{MaskPaintAction, MaskPaintMode};
use kura_engine::paint::{Brush, BrushShape, FixedPointList, PointList};
use kura_engine::session::{CommitMode, Edit};
use kura_engine::{EngineError, math};
use kura_test_support::testing::bench::cases::{EditFn, PHOTO_LEVEL, save_jpeg};
use kura_test_support::testing::bench::path::Step;
use kura_test_support::testing::bench::{PHOTO_FALLBACK, Stats, measure};
use serde_json::{Value as J, json};

use super::batch::{match_record, save_fresh_format, save_once_format_timed};
use super::editor::{Editor, check_paths};
use super::report::{Record, emit};
use super::{Ctx, Photo, clock, load1};

const MIB: f64 = (1u64 << 20) as f64;
const FX: i64 = 256;

fn at(case: &str) -> impl Fn(EngineError) -> String + '_ {
    move |e| format!("{case}: {e}")
}

fn hash(bytes: &[u8]) -> Digest {
    Digest(*blake3::hash(bytes).as_bytes())
}

fn median_signed(mut xs: Vec<f64>) -> f64 {
    if xs.is_empty() {
        return 0.0;
    }
    xs.sort_by(f64::total_cmp);
    let rank = (50 * xs.len()).div_ceil(100).clamp(1, xs.len());
    xs[rank - 1]
}

fn push_node(g: &mut Graph, op: &str, params: J, inputs: Vec<PortRef>, seed: u64) -> NodeId {
    let id = NodeId(g.next_id);
    g.next_id += 1;
    g.nodes.push(Node {
        id,
        op: op.into(),
        v: 1,
        params,
        inputs,
        seed,
        enabled: true,
        meta: None,
    });
    id
}

fn set(node: NodeId, key: &'static str, f: impl Fn(usize) -> J + Send + Sync + 'static) -> EditFn {
    std::sync::Arc::new(move |i| Edit::SetParam {
        node,
        key: key.into(),
        value: f(i),
    })
}

/// 64 頂点の閉じた有機的な投げ縄／多角形パス（単位 `1/256 px`）を生成する。
fn lasso_path(w: u32, h: u32, step: usize) -> FixedPointList {
    const N: usize = 64;
    let wf = f64::from(w.max(16));
    let hf = f64::from(h.max(16));
    let cx = wf * 0.5 + (step as f64) * 0.75;
    let cy = hf * 0.5 + ((step % 17) as f64 - 8.0) * 0.5;
    let rx = wf * (0.24 + 0.0015 * ((step % 40) as f64));
    let ry = hf * (0.26 + 0.0012 * ((step % 40) as f64));
    let mut pts = Vec::with_capacity(N);
    for k in 0..N {
        let theta = 2.0 * std::f64::consts::PI * (k as f64) / (N as f64);
        let wobble = 1.0
            + 0.14 * math::sin(theta * 5.0 + (step as f64) * 0.05)
            + 0.07 * math::cos(theta * 3.0);
        let px = (cx + rx * wobble * math::cos(theta)).clamp(1.0, wf - 1.0);
        let py = (cy + ry * wobble * math::sin(theta)).clamp(1.0, hf - 1.0);
        pts.push(IPoint {
            x: (px * (FX as f64)).round() as i64,
            y: (py * (FX as f64)).round() as i64,
        });
    }
    FixedPointList(pts)
}

/// 1 回のブラシマスク追記ストロークを作る（`--quick` でも座標が画像内に収まるよう寸法比で組む）。
fn mask_paint_stroke(w: u32, h: u32, i: usize) -> J {
    let wi = i64::from(w.max(8));
    let hi = i64::from(h.max(8));
    let steps = 48usize;
    let y_base = ((i as i64 * 73 + 17) % (hi - 4).max(1)) + 2;
    let x0 = (wi / 10 + (i as i64 * 19) % (wi / 3).max(1)).clamp(1, wi - 2);
    let span = (wi / 4).max(4);
    let mut pts = Vec::with_capacity(steps);
    for k in 0..steps {
        let t = k as i64;
        let x = (x0 + t * span / (steps as i64)).clamp(0, wi - 1);
        let dy = ((t * 3 + i as i64) % 19) - 9;
        let y = (y_base + dy * hi / 4000).clamp(0, hi - 1);
        pts.push(IPoint { x, y });
    }
    let size = if w >= 1000 { 64 } else { 8 };
    let action = MaskPaintAction {
        mode: if i % 5 == 4 {
            MaskPaintMode::Subtract
        } else {
            MaskPaintMode::Add
        },
        value: 255,
        brush: Brush {
            shape: BrushShape::Circle,
            size,
        },
        points: PointList(pts),
    };
    serde_json::to_value(action).unwrap_or_else(|_| json!({}))
}

struct DiamondDoc {
    graph: Graph,
    upstream_tone: NodeId,
    adjust_curves: NodeId,
    mask_refine: NodeId,
}

/// 24MP マスク付き調整ダイヤモンド文書：
/// `in0 → adjust.tone(upstream) → layer.blend(spine, adjust.curves(spine), mask.refine(mask.shape(ellipse, spine)))`
fn build_masked_diamond_doc(w: u32, h: u32) -> DiamondDoc {
    let mut g = Graph::new_single();
    let wi = i64::from(w.max(8));
    let hi = i64::from(h.max(8));

    let tone = push_node(
        &mut g,
        "adjust.tone",
        json!({ "contrast": 10.0, "highlights": -10.0, "shadows": 12.0 }),
        vec![PortRef::Input { id: InputId(0) }],
        1,
    );
    let spine = PortRef::Node { id: tone };

    let curves = push_node(
        &mut g,
        "adjust.curves",
        json!({ "master": [[0.0, 0.0], [0.25, 0.18], [0.75, 0.80], [1.0, 1.0]] }),
        vec![spine],
        2,
    );
    let shape = push_node(
        &mut g,
        "mask.shape",
        json!({
            "kind": "ellipse",
            "rect": {
                "x": (wi / 5) * FX,
                "y": (hi / 5) * FX,
                "w": (wi * 3 / 5) * FX,
                "h": (hi * 3 / 5) * FX,
            },
            "antialias": true,
            "format": "gray8"
        }),
        vec![spine],
        3,
    );
    let refine = push_node(
        &mut g,
        "mask.refine",
        json!({ "morph": 12, "feather": 0.0, "invert": false }),
        vec![PortRef::Node { id: shape }],
        4,
    );
    let blend = push_node(
        &mut g,
        "layer.blend",
        json!({ "mode": "normal", "opacity": 0.85, "offset": { "x": 0, "y": 0 } }),
        vec![
            spine,
            PortRef::Node { id: curves },
            PortRef::Node { id: refine },
        ],
        5,
    );
    g.outputs[0].from = PortRef::Node { id: blend };
    DiamondDoc {
        graph: g,
        upstream_tone: tone,
        adjust_curves: curves,
        mask_refine: refine,
    }
}

/// 参考保存用：マスク付き調整ダイヤモンド＋`mask.color_range`→`mask.fill` 構成。
fn build_save_masked_fill_doc(w: u32, h: u32) -> Graph {
    let mut doc = build_masked_diamond_doc(w, h);
    let prev = doc.graph.outputs[0].from;
    let cr = push_node(
        &mut doc.graph,
        "mask.color_range",
        json!({ "color": [110, 140, 180], "tolerance": 36, "softness": 16, "format": "gray8" }),
        vec![prev],
        6,
    );
    let fill = push_node(
        &mut doc.graph,
        "mask.fill",
        json!({ "color": [230, 160, 80, 200], "opacity": 0.6, "blend": "over" }),
        vec![prev, PortRef::Node { id: cr }],
        7,
    );
    doc.graph.outputs[0].from = PortRef::Node { id: fill };
    doc.graph
}

/// NFR-16 保存照合用：`mask.color_range`→`mask.erase`（不透明→RGBA8 自動昇格・PNG 出力）。
fn build_save_masked_erase_doc() -> Graph {
    let mut g = Graph::new_single();
    let cr = push_node(
        &mut g,
        "mask.color_range",
        json!({ "color": [110, 140, 180], "tolerance": 36, "softness": 16, "format": "gray8" }),
        vec![PortRef::Input { id: InputId(0) }],
        1,
    );
    let erase = push_node(
        &mut g,
        "mask.erase",
        json!({ "opacity": 0.8 }),
        vec![PortRef::Input { id: InputId(0) }, PortRef::Node { id: cr }],
        2,
    );
    g.outputs[0].from = PortRef::Node { id: erase };
    g
}

#[derive(Clone, Copy)]
enum StepKind {
    Preview,
    CommitStep,
}

struct PreviewCase {
    case: &'static str,
    item: &'static str,
    graph: Graph,
    node: NodeId,
    edit: EditFn,
    step_kind: StepKind,
    note: &'static str,
    check_nfr16: bool,
    expect_max_misses: Option<u64>,
}

fn preview_cases(w: u32, h: u32) -> Vec<PreviewCase> {
    let wi = i64::from(w.max(16));
    let hi = i64::from(h.max(16));

    // 1. mask.shape(rect)
    let mut g_rect = Graph::new_single();
    let n_rect = push_node(
        &mut g_rect,
        "mask.shape",
        json!({
            "kind": "rect",
            "rect": { "x": (wi / 10) * FX, "y": (hi / 10) * FX, "w": (wi * 2 / 5) * FX, "h": (hi * 2 / 5) * FX },
            "antialias": true,
            "format": "gray8"
        }),
        vec![PortRef::Input { id: InputId(0) }],
        1,
    );
    g_rect.outputs[0].from = PortRef::Node { id: n_rect };

    // 2. mask.shape(ellipse)
    let mut g_ellipse = Graph::new_single();
    let n_ellipse = push_node(
        &mut g_ellipse,
        "mask.shape",
        json!({
            "kind": "ellipse",
            "rect": { "x": (wi / 10) * FX, "y": (hi / 10) * FX, "w": (wi * 2 / 5) * FX, "h": (hi * 2 / 5) * FX },
            "antialias": true,
            "format": "gray8"
        }),
        vec![PortRef::Input { id: InputId(0) }],
        1,
    );
    g_ellipse.outputs[0].from = PortRef::Node { id: n_ellipse };

    // 3. mask.shape(path: 64 頂点投げ縄／多角形)
    let mut g_path = Graph::new_single();
    let init_path = lasso_path(w, h, 0);
    let n_path = push_node(
        &mut g_path,
        "mask.shape",
        json!({
            "kind": "path",
            "path": [init_path],
            "fillRule": "nonzero",
            "antialias": true,
            "format": "gray8"
        }),
        vec![PortRef::Input { id: InputId(0) }],
        1,
    );
    g_path.outputs[0].from = PortRef::Node { id: n_path };

    // 4. mask.wand(contiguous = true)（Preview::FullOnly 等倍 BFS＋Downscale ゼロタイル短絡）
    let mut g_wand_c = Graph::new_single();
    let n_wand_c = push_node(
        &mut g_wand_c,
        "mask.wand",
        json!({
            "at": { "x": wi / 2, "y": hi / 2 },
            "tolerance": 20,
            "connectivity": "four",
            "contiguous": true,
            "format": "gray8"
        }),
        vec![PortRef::Input { id: InputId(0) }],
        1,
    );
    g_wand_c.outputs[0].from = PortRef::Node { id: n_wand_c };

    // 5. mask.wand(contiguous = false)（Preview::Scaled）
    let mut g_wand_g = Graph::new_single();
    let n_wand_g = push_node(
        &mut g_wand_g,
        "mask.wand",
        json!({
            "at": { "x": wi / 2, "y": hi / 2 },
            "tolerance": 20,
            "connectivity": "four",
            "contiguous": false,
            "format": "gray8"
        }),
        vec![PortRef::Input { id: InputId(0) }],
        1,
    );
    g_wand_g.outputs[0].from = PortRef::Node { id: n_wand_g };

    // 6. mask.color_range
    let mut g_cr = Graph::new_single();
    let n_cr = push_node(
        &mut g_cr,
        "mask.color_range",
        json!({
            "color": [110, 140, 180],
            "tolerance": 24,
            "softness": 16,
            "format": "gray8"
        }),
        vec![PortRef::Input { id: InputId(0) }],
        1,
    );
    g_cr.outputs[0].from = PortRef::Node { id: n_cr };

    // 7. mask.paint（新規筆マスク：mask.shape(empty) → mask.paint への 1 ストローク AppendItems 追記）
    let mut g_paint = Graph::new_single();
    let n_empty = push_node(
        &mut g_paint,
        "mask.shape",
        json!({ "kind": "empty", "format": "gray8" }),
        vec![PortRef::Input { id: InputId(0) }],
        1,
    );
    let n_paint = push_node(
        &mut g_paint,
        "mask.paint",
        json!({ "actions": [] }),
        vec![PortRef::Node { id: n_empty }],
        2,
    );
    g_paint.outputs[0].from = PortRef::Node { id: n_paint };

    // 8. mask.refine（選択整え：morph＋feather 併用スイープ）
    let mut g_refine = Graph::new_single();
    let n_ref_shp = push_node(
        &mut g_refine,
        "mask.shape",
        json!({
            "kind": "ellipse",
            "rect": { "x": (wi / 5) * FX, "y": (hi / 5) * FX, "w": (wi * 3 / 5) * FX, "h": (hi * 3 / 5) * FX },
            "antialias": true,
            "format": "gray8"
        }),
        vec![PortRef::Input { id: InputId(0) }],
        1,
    );
    let n_refine = push_node(
        &mut g_refine,
        "mask.refine",
        json!({ "morph": 0, "feather": 12.0, "invert": false }),
        vec![PortRef::Node { id: n_ref_shp }],
        2,
    );
    g_refine.outputs[0].from = PortRef::Node { id: n_refine };

    // 9〜11. マスク付き調整ダイヤモンド
    let d_adj = build_masked_diamond_doc(w, h);
    let d_ref = build_masked_diamond_doc(w, h);
    let d_up = build_masked_diamond_doc(w, h);

    let dx_step = (wi / 250).max(1);
    let dy_step = (hi / 250).max(1);
    let base_rx = (wi / 10) * FX;
    let base_ry = (hi / 10) * FX;
    let base_rw = (wi * 2 / 5) * FX;
    let base_rh = (hi * 2 / 5) * FX;

    vec![
        PreviewCase {
            case: "photo-mask-rect",
            item: "選択の編集操作：矩形選択（mask.shape rect）のドラッグ 1 操作",
            graph: g_rect,
            node: n_rect,
            edit: set(n_rect, "rect", move |i| {
                let k = (i % 80) as i64 + 1;
                json!({
                    "x": base_rx,
                    "y": base_ry,
                    "w": base_rw + k * dx_step * FX / 2,
                    "h": base_rh + k * dy_step * FX / 2,
                })
            }),
            step_kind: StepKind::Preview,
            note: "Reach::Empty 形参照・整数スキャンライン",
            check_nfr16: true,
            expect_max_misses: Some(1),
        },
        PreviewCase {
            case: "photo-mask-ellipse",
            item: "選択の編集操作：楕円選択（mask.shape ellipse）のドラッグ 1 操作",
            graph: g_ellipse,
            node: n_ellipse,
            edit: set(n_ellipse, "rect", move |i| {
                let k = (i % 80) as i64 + 1;
                json!({
                    "x": base_rx,
                    "y": base_ry,
                    "w": base_rw + k * dx_step * FX / 2,
                    "h": base_rh + k * dy_step * FX / 2,
                })
            }),
            step_kind: StepKind::Preview,
            note: "Reach::Empty 形参照・1/512 px 8×8 楕円 AA",
            check_nfr16: true,
            expect_max_misses: Some(1),
        },
        PreviewCase {
            case: "photo-mask-path",
            item: "選択の編集操作：投げ縄／多角形（mask.shape path 64 頂点）の 1 操作",
            graph: g_path,
            node: n_path,
            edit: set(n_path, "path", move |i| {
                json!([lasso_path(w, h, (i % 80) + 1)])
            }),
            step_kind: StepKind::Preview,
            note: "Reach::Empty 形参照・64 頂点 8×8 パス AA",
            check_nfr16: true,
            expect_max_misses: Some(1),
        },
        PreviewCase {
            case: "photo-mask-wand-contiguous",
            item: "選択の編集操作：自動選択（mask.wand contiguous=true、等倍 BFS＋Downscale）の許容差 1 操作",
            graph: g_wand_c,
            node: n_wand_c,
            edit: set(n_wand_c, "tolerance", |i| json!(21 + (i % 40))),
            step_kind: StepKind::Preview,
            note: "Preview::FullOnly 等倍連結 BFS＋Downscale ゼロタイル短絡（§21.8）",
            check_nfr16: true,
            expect_max_misses: None,
        },
        PreviewCase {
            case: "photo-mask-wand-global",
            item: "選択の編集操作：自動選択（mask.wand contiguous=false、縮小レベル）の許容差 1 操作",
            graph: g_wand_g,
            node: n_wand_g,
            edit: set(n_wand_g, "tolerance", |i| json!(21 + (i % 40))),
            step_kind: StepKind::Preview,
            note: "Preview::Scaled レベル 2 全域同色選択",
            check_nfr16: true,
            expect_max_misses: Some(1),
        },
        PreviewCase {
            case: "photo-mask-color-range",
            item: "選択の編集操作：色域選択（mask.color_range）の許容差 1 操作",
            graph: g_cr,
            node: n_cr,
            edit: set(n_cr, "tolerance", |i| json!(25 + (i % 60))),
            step_kind: StepKind::Preview,
            note: "Preview::Scaled レベル 2・Origin::Free ユークリッド色域",
            check_nfr16: true,
            expect_max_misses: Some(1),
        },
        PreviewCase {
            case: "photo-mask-paint",
            item: "選択の編集操作：ブラシで選ぶ（mask.shape(empty)→mask.paint 1 ストローク AppendItems）",
            graph: g_paint,
            node: n_paint,
            edit: std::sync::Arc::new(move |i| Edit::AppendItems {
                node: n_paint,
                field: "actions".into(),
                items: vec![mask_paint_stroke(w, h, i)],
            }),
            step_kind: StepKind::CommitStep,
            note: "Preview::FullOnly 差分 apply_appended＋Downscale 変更タイルのみ",
            check_nfr16: true,
            expect_max_misses: None,
        },
        PreviewCase {
            case: "photo-mask-refine",
            item: "選択の編集操作：整える（mask.refine morph＋feather=12 併用）の 1 操作",
            graph: g_refine,
            node: n_refine,
            edit: set(n_refine, "morph", |i| json!(1 + (i % 40) as i32)),
            step_kind: StepKind::Preview,
            note: "正 8 角形 4 パス VHGW＋blur_core 併用（mask.shape ヒット）",
            check_nfr16: true,
            expect_max_misses: Some(1),
        },
        PreviewCase {
            case: "photo-masked-adjust-drag",
            item: "マスク付き調整ダイヤモンド（curves＋mask.refine）の調整本体ドラッグ 1 操作",
            graph: d_adj.graph,
            node: d_adj.adjust_curves,
            edit: set(d_adj.adjust_curves, "master", |i| {
                let y = 0.20 + 0.002 * ((i % 80) as f64);
                json!([[0.0, 0.0], [0.25, y], [0.75, 0.80], [1.0, 1.0]])
            }),
            step_kind: StepKind::Preview,
            note: "マスクブランチ・上流メインチェーンキャッシュヒット（misses = 2）",
            check_nfr16: true,
            expect_max_misses: Some(2),
        },
        PreviewCase {
            case: "photo-masked-refine-drag",
            item: "マスク付き調整ダイヤモンドの末尾 mask.refine（morph=12＋feather）ドラッグ 1 操作",
            graph: d_ref.graph,
            node: d_ref.mask_refine,
            edit: set(d_ref.mask_refine, "feather", |i| {
                json!(2.5 + 0.5 * ((i % 80) as f64))
            }),
            step_kind: StepKind::Preview,
            note: "調整本体・mask.shape ヒット（misses = 2）",
            check_nfr16: true,
            expect_max_misses: Some(2),
        },
        PreviewCase {
            case: "photo-masked-upstream-drag",
            item: "マスク付き調整の上流メインチェーン（adjust.tone）ドラッグ 1 操作（Reach::Empty マスクブランチヒット確認）",
            graph: d_up.graph,
            node: d_up.upstream_tone,
            edit: set(d_up.upstream_tone, "contrast", |i| {
                json!(10.5 + 0.5 * ((i % 80) as f64))
            }),
            step_kind: StepKind::Preview,
            note: "Reach::Empty 形指紋で mask.shape→mask.refine 再計算 0 回（misses = 3）",
            check_nfr16: false,
            expect_max_misses: Some(3),
        },
    ]
}

/// 入口：選んだ NFR（11・16）に応じて M21 の選択・マスク 24MP プレビューと参考保存・決定性照合を測る。
pub(super) fn bench(ctx: &mut Ctx, check: bool) -> Result<(), String> {
    if ctx.wants(11) || check {
        preview(ctx, ctx.wants(11), check)?;
        save_ref(ctx, ctx.wants(11), check)?;
    }
    Ok(())
}

/// NFR-11：24MP レベル 2 の選択の編集操作（7 種＋整え）とマスク付き調整・マスク整えドラッグ。
fn preview(ctx: &mut Ctx, timed: bool, check: bool) -> Result<(), String> {
    let photo = ctx.photo()?.clone();
    let photo_note = if photo.suffix.is_empty() {
        String::new()
    } else {
        photo.label.clone()
    };
    let (w, h) = match &photo.value {
        kura_engine::Value::Image(im) => (im.px.width(), im.px.height()),
        _ => return Err("写真が画像ではありません".into()),
    };
    let source = Digest([0xB1; 32]);
    let cases = preview_cases(w, h);
    let threads_list = if timed {
        ctx.preview_set()
    } else {
        vec![ctx.opts.preview_threads]
    };

    for threads in threads_list {
        let rt = ctx.runtime(threads)?;
        let judged = threads == ctx.opts.preview_threads;
        for pc in &cases {
            if !timed && !(check && judged && pc.check_nfr16) {
                continue;
            }
            let level = PHOTO_LEVEL;
            let item = format!("{}（レベル {level}）", pc.item);
            let load = load1();
            let mut editor =
                Editor::open(&rt, &pc.graph, photo.value.clone(), source, pc.node, level)
                    .map_err(at(pc.case))?;
            let (warmup, n) = if timed {
                (ctx.sizes.edit_warmup, ctx.sizes.edit_n)
            } else {
                (0, 1)
            };
            let c = clock();
            let mut levels = Vec::new();
            let mut max_misses = 0u64;
            let mut total_hits = 0u64;
            let stats = measure(&c, warmup, n, |i| {
                let edit = (pc.edit)(i);
                let step = match pc.step_kind {
                    StepKind::Preview => Step::Preview(edit),
                    StepKind::CommitStep => Step::Commit(edit, CommitMode::Step),
                };
                let out = editor.step(step, level)?;
                levels.push(out.level);
                if i >= warmup {
                    max_misses = max_misses.max(out.rendered.stats.misses);
                    total_hits += out.rendered.stats.hits;
                }
                Ok(out)
            })
            .map_err(at(pc.case))?;

            if timed {
                let fallback = levels.iter().any(|l| *l != level);
                let mut r = Record::timed(
                    ctx.run, 11, "preview", pc.case, &item, threads, stats, judged, load,
                )
                .with_note(pc.note)
                .with_note(&photo_note);
                r.stage = levels.last().copied();
                if fallback {
                    r = r.with_note(PHOTO_FALLBACK).into_reference();
                }
                r.extra = json!({
                    "max_misses": max_misses,
                    "hits_total": total_hits,
                    "cache_mib": editor.ed.cache().bytes() as f64 / MIB,
                    "pinned_mib": editor.ed.cache().pinned_bytes() as f64 / MIB,
                });
                if let Some(want) = pc.expect_max_misses
                    && max_misses > want
                {
                    r = r.with_note(&format!(
                        "測った回でノード再計算が最大 {max_misses} 回（期待 ≤ {want} 回）"
                    ));
                }
                ctx.push(r);
            }
            if check && judged && pc.check_nfr16 {
                check_paths(ctx, &mut editor, pc.case, &item, threads)?;
            }
        }
    }
    Ok(())
}

/// 参考記録：24MP 等倍保存（JPEG q90）のマスク付き調整ダイヤモンド＋`mask.fill` と、
/// `mask.fill` / `mask.erase` の NFR-16 決定性照合。
fn save_ref(ctx: &mut Ctx, timed: bool, check: bool) -> Result<(), String> {
    let photo: Photo = ctx.photo()?.clone();
    let (w, h) = match &photo.value {
        kura_engine::Value::Image(im) => (im.px.width(), im.px.height()),
        _ => return Err("写真が画像ではありません".into()),
    };
    let z = ctx.sizes.clone();
    let (warmup, n) = if timed {
        (z.save_warmup, z.save_n)
    } else {
        (0, 1)
    };
    let jpeg_opts = save_jpeg();
    let png_opts = json!({ "compression": "fast" });
    let g_base = Graph::new_single();
    let g_masked_fill = build_save_masked_fill_doc(w, h);
    let g_masked_erase = build_save_masked_erase_doc();

    let threads_list = if timed {
        ctx.bulk_set()
    } else {
        vec![ctx.opts.bulk_threads]
    };

    for threads in threads_list {
        let rt = ctx.runtime(threads)?;
        let judged = threads == ctx.opts.bulk_threads;
        if !timed && !(check && judged) {
            continue;
        }
        let out_jpg = ctx.tmp.join(format!("m21-save-{threads}.jpg"));
        let c = clock();
        let load = load1();

        let docs = [&g_base, &g_masked_fill];
        let mut times: [Vec<u64>; 2] = Default::default();
        let mut renders: [Vec<u64>; 2] = Default::default();
        let mut encodes: [Vec<u64>; 2] = Default::default();
        let mut est_peaks = [0u64; 2];
        let mut last_fill = Vec::new();

        for i in 0..warmup + n {
            for step in 0..2 {
                let k = (i + step) % 2;
                let t0 = c();
                let (bytes, est_peak, render_ns, encode_ns) = save_once_format_timed(
                    &rt,
                    &ctx.codecs,
                    docs[k],
                    &photo.path,
                    photo.format,
                    "jpeg",
                    &jpeg_opts,
                    &out_jpg,
                )
                .map_err(at("photo-save-masked-diamond-fill"))?;
                let dt = c().saturating_sub(t0);
                est_peaks[k] = est_peaks[k].max(est_peak);
                if i >= warmup {
                    times[k].push(dt);
                    renders[k].push(render_ns);
                    encodes[k].push(encode_ns);
                }
                if k == 1 && i + 1 == warmup + n {
                    last_fill = bytes;
                }
            }
        }
        let _ = std::fs::remove_file(&out_jpg);

        if timed {
            let base_stats = Stats::from_samples(times[0].clone()).ok_or("基準時間がありません")?;
            let base_encode =
                Stats::from_samples(encodes[0].clone()).ok_or("基準符号化時間がありません")?;
            let total_stats =
                Stats::from_samples(times[1].clone()).ok_or("保存時間がありません")?;
            let render_stats =
                Stats::from_samples(renders[1].clone()).ok_or("描画時間がありません")?;
            let encode_stats =
                Stats::from_samples(encodes[1].clone()).ok_or("符号化時間がありません")?;
            let deltas: Vec<u64> = times[1]
                .iter()
                .zip(&times[0])
                .map(|(a, b)| a.saturating_sub(*b))
                .collect();
            let signed_deltas_ms: Vec<f64> = times[1]
                .iter()
                .zip(&times[0])
                .map(|(a, b)| (*a as f64 - *b as f64) / 1e6)
                .collect();
            let delta_stats = Stats::from_samples(deltas).ok_or("差の時間がありません")?;
            let mut r = Record::timed(
                ctx.run,
                13,
                "save",
                "photo-save-masked-diamond-fill",
                &format!(
                    "24MP 等倍保存（JPEG q90）の増分：マスク付き調整ダイヤモンド＋mask.fill（{}・参考）",
                    photo.label
                ),
                threads,
                delta_stats,
                false,
                load,
            )
            .into_reference()
            .with_note("同じ回の空グラフ JPEG q90 保存との差の中央値（参考記録）");
            r.extra = json!({
                "base_p50_ms": base_stats.p50 as f64 / 1e6,
                "total_p50_ms": total_stats.p50 as f64 / 1e6,
                "total_max_ms": total_stats.max as f64 / 1e6,
                "delta_signed_p50_ms": median_signed(signed_deltas_ms),
                "render_p50_ms": render_stats.p50 as f64 / 1e6,
                "encode_p50_ms": encode_stats.p50 as f64 / 1e6,
                "base_encode_p50_ms": base_encode.p50 as f64 / 1e6,
                "estimate_peak_mib": est_peaks[1] as f64 / MIB,
            });
            ctx.push(r);
            emit(&format!(
                "  M21 保存基準（{threads} スレッド）：JPEG 空 {:.1} ms（符号化 {:.1} ms）",
                base_stats.p50 as f64 / 1e6,
                base_encode.p50 as f64 / 1e6,
            ));
        }

        if check && judged {
            let mut fresh_fill = Vec::new();
            for t in ctx.check_threads() {
                let b =
                    save_fresh_format(&ctx.codecs, &g_masked_fill, &photo, "jpeg", &jpeg_opts, t)?;
                fresh_fill.push((t, hash(&b)));
            }
            match_record(
                ctx,
                "photo-save-masked-diamond-fill",
                "M21 マスク付き調整＋mask.fill 保存の JPEG バイト列",
                threads,
                &hash(&last_fill),
                &fresh_fill,
            );

            let out_png = ctx.tmp.join(format!("m21-erase-{threads}.png"));
            let (erase_bytes, _, _, _) = save_once_format_timed(
                &rt,
                &ctx.codecs,
                &g_masked_erase,
                &photo.path,
                photo.format,
                "png",
                &png_opts,
                &out_png,
            )
            .map_err(at("photo-save-masked-erase"))?;
            let _ = std::fs::remove_file(&out_png);
            let mut fresh_erase = Vec::new();
            for t in ctx.check_threads() {
                let b =
                    save_fresh_format(&ctx.codecs, &g_masked_erase, &photo, "png", &png_opts, t)?;
                fresh_erase.push((t, hash(&b)));
            }
            match_record(
                ctx,
                "photo-save-masked-erase",
                "M21 mask.erase 保存の PNG バイト列",
                threads,
                &hash(&erase_bytes),
                &fresh_erase,
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::super::{run, runtime};
    use super::*;
    use kura_engine::testgen::InputGen;

    /// 全 11 件の M21 プレビュースイープが初期パラメータと一度も交差せず 40 回すべて一意であること、
    /// マスク付き調整ドラッグでマスクブランチが再計算 0 回（`misses <= 2`）、上流メインチェーンドラッグで `Reach::Empty` 形指紋により
    /// `mask.shape → mask.refine` が 100% キャッシュヒットすること（`misses <= 3`）、
    /// およびメインチェーン上流＋`mask.shape(empty) → mask.paint` でメインチェーンがレベル 2 に留まることを常時検証する。
    #[test]
    fn preview_sweeps_never_hit_initial_params_and_reach_empty_keeps_mask_hits() {
        let cases = preview_cases(6000, 4000);
        assert_eq!(cases.len(), 11);
        for pc in &cases {
            let init_node = pc.graph.nodes.iter().find(|n| n.id == pc.node).unwrap();
            let mut seen = BTreeSet::new();
            for i in 0..40 {
                match (pc.edit)(i) {
                    Edit::SetParam { key, value, .. } => {
                        let init_val = init_node.params.get(&key);
                        assert_ne!(
                            Some(&value),
                            init_val,
                            "{}: i={i} で初期値と一致しキャッシュヒットします（{value}）",
                            pc.case
                        );
                        let canon = serde_json::to_string(&value).unwrap();
                        assert!(
                            seen.insert(canon),
                            "{}: i={i} で既出の値と重複しました（{value}）",
                            pc.case
                        );
                    }
                    Edit::AppendItems { items, .. } => {
                        assert_eq!(items.len(), 1, "{}: 1 ストローク追記", pc.case);
                        let canon = serde_json::to_string(&items[0]).unwrap();
                        assert!(
                            seen.insert(canon),
                            "{}: i={i} で既出のストロークと重複しました",
                            pc.case
                        );
                    }
                    other => panic!("{}: 想定外の Edit {:?}", pc.case, other),
                }
            }
        }

        // 小画像で全ケースをレベル 2 実行し、misses 契約とフォールバックなしを検証する
        let rt = runtime(3, 3, Some(1 << 30)).unwrap();
        let photo = InputGen::Photo {
            w: 120,
            h: 80,
            seed: 7,
        }
        .generate()
        .unwrap();
        let small_cases = preview_cases(120, 80);
        for pc in &small_cases {
            let mut editor = Editor::open(
                &rt,
                &pc.graph,
                photo.clone(),
                Digest([0xB1; 32]),
                pc.node,
                PHOTO_LEVEL,
            )
            .unwrap();
            for i in 0..3 {
                let edit = (pc.edit)(i);
                let step = match pc.step_kind {
                    StepKind::Preview => Step::Preview(edit),
                    StepKind::CommitStep => Step::Commit(edit, CommitMode::Step),
                };
                let out = editor.step(step, PHOTO_LEVEL).unwrap();
                assert_eq!(out.level, PHOTO_LEVEL, "{}: レベル 0 に落ちました", pc.case);
                if let Some(want) = pc.expect_max_misses {
                    assert!(
                        out.rendered.stats.misses <= want,
                        "{}: i={i} で再計算が {} 回（期待 ≤ {want} 回）",
                        pc.case,
                        out.rendered.stats.misses
                    );
                }
            }
        }

        // メインチェーン上流の調整 ＋ mask.shape(empty, spine) → mask.paint のダイヤモンドでメインチェーンがレベル 2 に留まることを検証する
        let mut g = Graph::new_single();
        let adj = push_node(
            &mut g,
            "adjust.exposure",
            json!({ "ev": 0.3 }),
            vec![PortRef::Input { id: InputId(0) }],
            1,
        );
        let top = push_node(
            &mut g,
            "adjust.tone",
            json!({ "contrast": 15.0 }),
            vec![PortRef::Node { id: adj }],
            2,
        );
        let empty = push_node(
            &mut g,
            "mask.shape",
            json!({ "kind": "empty", "format": "gray8" }),
            vec![PortRef::Node { id: adj }],
            3,
        );
        let mp = push_node(
            &mut g,
            "mask.paint",
            json!({ "actions": [mask_paint_stroke(120, 80, 0)] }),
            vec![PortRef::Node { id: empty }],
            4,
        );
        let blend = push_node(
            &mut g,
            "layer.blend",
            json!({ "mode": "normal", "opacity": 0.9, "offset": { "x": 0, "y": 0 } }),
            vec![
                PortRef::Node { id: adj },
                PortRef::Node { id: top },
                PortRef::Node { id: mp },
            ],
            5,
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        let engine = kura_engine::render::Engine::new().unwrap();
        let plan = engine
            .compile(
                &g,
                &std::collections::BTreeMap::from([(InputId(0), photo.shape())]),
            )
            .unwrap();
        let lp = engine.plan_level(&plan, PHOTO_LEVEL).unwrap();
        assert_eq!(lp.plan.level(), PHOTO_LEVEL);
        assert_eq!(
            lp.plan.node_level(adj),
            Some(PHOTO_LEVEL),
            "Reach::Empty によりメインチェーンの adjust.exposure はレベル 2 に留まる必要があります"
        );
    }

    /// `--quick --only 11,16 --group masks` が debug でも通り、全 M21 ケースと NFR-16 が記録される。
    #[test]
    fn quick_m21_masks_bench_runs() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("m21.json");
        let args: Vec<String> = [
            "--quick",
            "--only",
            "11,16",
            "--group",
            "masks",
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
            "photo-mask-rect",
            "photo-mask-ellipse",
            "photo-mask-path",
            "photo-mask-wand-contiguous",
            "photo-mask-wand-global",
            "photo-mask-color-range",
            "photo-mask-paint",
            "photo-mask-refine",
            "photo-masked-adjust-drag",
            "photo-masked-refine-drag",
            "photo-masked-upstream-drag",
        ] {
            assert!(
                records.iter().any(|r| r["nfr"] == 11 && r["case"] == case),
                "NFR-11 の記録 {case} がありません"
            );
        }
        assert!(
            records.iter().any(|r| r["nfr"] == 13
                && r["case"] == "photo-save-masked-diamond-fill"
                && r["verdict"] == "record"),
            "参考保存記録 photo-save-masked-diamond-fill がありません"
        );
        for case in [
            "photo-mask-rect",
            "photo-mask-ellipse",
            "photo-mask-path",
            "photo-mask-wand-contiguous",
            "photo-mask-wand-global",
            "photo-mask-color-range",
            "photo-mask-paint",
            "photo-mask-refine",
            "photo-masked-adjust-drag",
            "photo-masked-refine-drag",
            "photo-save-masked-diamond-fill",
            "photo-save-masked-erase",
        ] {
            assert!(
                records
                    .iter()
                    .any(|r| r["nfr"] == 16 && r["case"] == case && r["verdict"] == "pass"),
                "NFR-16 の照合 {case} が pass していません"
            );
        }
    }
}
