//! `bench edit` の機械学習マスク編集（M26 段 5。`--group ml`。docs/editing.md §26.7〜§26.8・requirements.md NFR-11・NFR-16）：
//!
//! 機械学習（Apple Vision）で生成した `Gray8` 固定マスク素材（`InputRole::Fixed`）を付けた 24MP 写真編集で、
//! 推論完了後の非破壊編集（`mask.refine`・`mask.paint`・被写体移動・差し替え背景調整・被写体色調整・10 層最上段編集）が
//! NFR-11（レベル 2 プレビュー `1500×1000`、`p95 ≤ 25 ms`）と NFR-16（判定スレッド数エディタ ⇔ 別エンジン・キャッシュなし
//! 一括 1・3・16 スレッド 1 ビット／1 バイト一致）を満たすことを実測する。
//!
//! - NFR-11（合成 24MP 写真 `6000×4000` のレベル 2 プレビュー `1500×1000`、`p95 ≤ 25 ms`）：
//!   1. `photo-ml-bg-remove-refine`：非破壊「背景を削除」（`image.blank` 透明下地＋`layer.blend`＋`mask.refine(ML 固定マスク)`）の
//!      `morph`＋`feather` 同時ドラッグ（`SetMultiParams`、`misses <= 2`）
//!   2. `photo-ml-mask-paint`：ML 固定マスク下流 `mask.paint` への 64px ブラシストローク追記（`AppendItems`＋`mask.refine`＋`layer.blend`、
//!      `Preview::FullOnly` 差分 `apply_appended`＋`Downscale` 変更タイル短絡）
//!   3. `photo-ml-layer-move`：背景削除済み ML マスク付き被写体レイヤーの移動（`layer.blend.offset` ドラッグ、`misses <= 1`）
//!   4. `photo-ml-new-bg-adjust`：差し替え背景（24MP 固定画像）の下で背景側 `adjust.tone` を調整（被写体＋ML マスクブランチキャッシュ保持、`misses <= 2`）
//!   5. `photo-ml-subject-adjust`：ML マスク付き被写体レイヤー側の `adjust.curves` 調整（ML マスク＋`mask.refine` キャッシュ保持、`misses <= 2`）
//!   6. `photo-ml-layers10-top`：10 層文書・最上段 ML マスク付き画像レイヤーの `mask.refine`＋`layer.blend.opacity` 同時編集
//!      （下層 8 層メインチェーンキャッシュピン保持、`misses <= 2`）
//! - NFR-16：全 6 ケースを判定スレッド数のエディタ経路 ⇔ 別エンジン・キャッシュなし一括経路（1・3・16 スレッド＋固定 PNG 1 バイト一致）で照合。

use std::collections::BTreeMap;
use std::sync::Arc;

use kura_engine::Digest;
use kura_engine::doc::{
    Graph, InputId, InputRole, InputSlot, LayerRole, Node, NodeId, NodeMeta, PortRef,
};
use kura_engine::geom::IPoint;
use kura_engine::ops::mask::paint::{MaskPaintAction, MaskPaintMode};
use kura_engine::paint::{Brush, BrushShape, PointList};
use kura_engine::render::cache::FingerprintedInput;
use kura_engine::render::delta::OutputChange;
use kura_engine::session::{CommitMode, Edit, NodeParamUpdate};
use kura_engine::testgen::InputGen;
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster};
use kura_engine::{EngineError, Value};
use kura_test_support::testing::bench::cases::{EditFn, PHOTO_LEVEL};
use kura_test_support::testing::bench::path::Step;
use kura_test_support::testing::bench::{PHOTO_FALLBACK, measure};
use serde_json::{Value as J, json};

use super::editor::{Editor, check_paths};
use super::report::Record;
use super::{Ctx, clock, load1};

const MIB: f64 = (1u64 << 20) as f64;
const SWEEP_CYCLE: usize = 79;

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
    role: Option<LayerRole>,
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
        meta: role.map(|r| NodeMeta {
            name: None,
            locked: false,
            role: Some(r),
        }),
    });
    id
}

/// `step = 0` が初期値、`step >= 1` は `1..=SWEEP_CYCLE` を巡回して初期値へ戻らない。
fn step_k(step: usize) -> usize {
    if step == 0 {
        0
    } else {
        1 + ((step - 1) % SWEEP_CYCLE)
    }
}

/// 現実的な被写体切り抜きを模擬する決定的な `Gray8` ソフトエッジマスク（背景 0・中央人物シルエット 255・境界グラデーション）。
///
/// 境界外（左右の背景帯）は完全 0 タイルになるため、実運用 Apple Vision 前景マスクと同じ疎タイル比率を持つ。
pub(crate) fn synth_ml_subject_mask(w: u32, h: u32) -> Result<(Value, Digest), String> {
    let wu = w as usize;
    let hu = h as usize;
    let mut rows = vec![0u8; wu.saturating_mul(hu)];
    let cx = f64::from(w) * 0.5;
    let cy_body = f64::from(h) * 0.58;
    let rx_body = (f64::from(w) * 0.22).max(8.0);
    let ry_body = (f64::from(h) * 0.30).max(8.0);
    let cy_head = f64::from(h) * 0.28;
    let r_head = (f64::from(w.min(h)) * 0.14).max(6.0);
    let feather = (f64::from(w.min(h)) * 0.008).clamp(1.5, 8.0);
    let inv_rx_b = 1.0 / rx_body;
    let inv_ry_b = 1.0 / ry_body;
    let inv_rh = 1.0 / r_head;

    for y in 0..hu {
        let yf = y as f64 + 0.5;
        let dy_b = (yf - cy_body) * inv_ry_b;
        let dy_b2 = dy_b * dy_b;
        let dy_h = (yf - cy_head) * inv_rh;
        let dy_h2 = dy_h * dy_h;
        // 頭部・胴体のどちらの縦範囲にも入らなければ全ゼロ行のままスキップ
        if dy_b2 > 1.35 && dy_h2 > 1.35 {
            continue;
        }
        let row = &mut rows[y * wu..(y + 1) * wu];
        for (x, dst) in row.iter_mut().enumerate() {
            let xf = x as f64 + 0.5;
            let dx_b = (xf - cx) * inv_rx_b;
            let d_body = (dx_b * dx_b + dy_b2).sqrt();
            let dx_h = (xf - cx) * inv_rh;
            let d_head = (dx_h * dx_h + dy_h2).sqrt();
            // 符号付き近似距離（px 換算、内側が負）
            let signed_px = ((d_body - 1.0) * rx_body.min(ry_body)).min((d_head - 1.0) * r_head);
            if signed_px <= -feather {
                *dst = 255;
            } else if signed_px < feather {
                let t = (feather - signed_px) / (2.0 * feather);
                *dst = (t * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    let px = Raster::from_rows(w, h, PixelFormat::Gray8, None, &rows)
        .map_err(|e| format!("ML マスク Raster 作成失敗: {e}"))?;
    let val = Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta::default(),
    }));
    let hash = val
        .digest()
        .map_err(|e| format!("ML マスクダイジェスト失敗: {e}"))?;
    Ok((val, hash))
}

/// ML マスク下流の `mask.paint` へ追記する 1 ストローク（全ステップで左右背景帯の未使用領域を塗るため空振り 0）。
fn ml_mask_paint_stroke(w: u32, h: u32, i: usize) -> J {
    let wi = i64::from(w.max(16));
    let hi = i64::from(h.max(16));
    let side_right = i % 2 == 1;
    let slot = i / 2;
    let cols = 4i64;
    let col = (slot as i64) % cols;
    let row = (slot as i64) / cols;
    let band_w = (wi / 5).max(8);
    let base_x = if side_right {
        wi - band_w + (col * band_w / cols)
    } else {
        (col * band_w / cols) + 2
    };
    let span_x = (band_w / (cols + 1)).max(4);
    let y_step = (hi / 24).max(3);
    let base_y = ((row * y_step + hi / 14) % (hi - 6).max(1)).clamp(2, hi - 3);
    let steps = 24usize;
    let mut pts = Vec::with_capacity(steps);
    for k in 0..steps {
        let x = (base_x + (k as i64) * span_x / (steps as i64)).clamp(1, wi - 2);
        let y = (base_y + ((k as i64 % 3) - 1)).clamp(1, hi - 2);
        pts.push(IPoint { x, y });
    }
    let size = if w >= 1000 { 64 } else { 8 };
    let action = MaskPaintAction {
        mode: MaskPaintMode::Add,
        value: 255,
        brush: Brush {
            shape: BrushShape::Circle,
            size,
        },
        points: PointList(pts),
    };
    serde_json::to_value(action).unwrap_or_else(|_| json!({}))
}

#[derive(Clone, Copy)]
enum StepKind {
    Preview,
    CommitStep,
}

struct MlCase {
    case: &'static str,
    item: &'static str,
    note: &'static str,
    graph: Graph,
    focus: NodeId,
    extra_inputs: Vec<(InputId, Digest, Value)>,
    edit: EditFn,
    step_kind: StepKind,
    expect_max_misses: Option<u64>,
}

fn build_cases(w: u32, h: u32) -> Result<Vec<MlCase>, String> {
    let (ml_mask, mask_hash) = synth_ml_subject_mask(w, h)?;
    let repl_bg = InputGen::Photo { w, h, seed: 2609 }
        .generate()
        .map_err(|e| format!("差し替え背景の生成失敗: {e}"))?;
    let repl_bg_hash = repl_bg
        .digest()
        .map_err(|e| format!("差し替え背景ダイジェスト失敗: {e}"))?;
    let small_w = (w / 5).max(16);
    let small_h = (h / 5).max(16);
    let overlay_img = InputGen::Noise {
        w: small_w,
        h: small_h,
        fmt: PixelFormat::Rgba8,
        seed: 2610,
    }
    .generate()
    .map_err(|e| format!("下層固定素材の生成失敗: {e}"))?;
    let overlay_hash = overlay_img
        .digest()
        .map_err(|e| format!("下層固定素材ダイジェスト失敗: {e}"))?;

    let mut cases = Vec::with_capacity(6);

    // ── 1. photo-ml-bg-remove-refine ──
    {
        let mut g = Graph::new_single();
        g.inputs.push(InputSlot {
            id: InputId(1),
            role: InputRole::Fixed { hash: mask_hash },
            decode: Default::default(),
        });
        let blank = push_node(
            &mut g,
            "image.blank",
            1,
            json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
            vec![],
            1,
            None,
        );
        let refine = push_node(
            &mut g,
            "mask.refine",
            1,
            json!({ "morph": 0, "feather": 0.0, "invert": false }),
            vec![PortRef::Input { id: InputId(1) }],
            2,
            None,
        );
        let blend = push_node(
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
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: refine },
            ],
            3,
            None,
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        let edit: EditFn = Arc::new(move |i| {
            let k = step_k(i + 1);
            let morph = (((k % 7) as i32) - 3) * 4;
            let feather = (2.0 + (k as f64) * 2.5).clamp(1.0, 220.0);
            Edit::SetMultiParams {
                updates: vec![
                    NodeParamUpdate {
                        node: refine,
                        key: "morph".into(),
                        value: json!(morph),
                    },
                    NodeParamUpdate {
                        node: refine,
                        key: "feather".into(),
                        value: json!(feather),
                    },
                ],
            }
        });
        cases.push(MlCase {
            case: "photo-ml-bg-remove-refine",
            item: "24MP ML 背景削除マスク整え（morph＋feather 同時ドラッグ）",
            note: "image.blank 透明下地＋ML 固定 Gray8 マスク＋mask.refine 同時編集（misses <= 2）",
            graph: g,
            focus: refine,
            extra_inputs: vec![(InputId(1), mask_hash, ml_mask.clone())],
            edit,
            step_kind: StepKind::Preview,
            expect_max_misses: Some(2),
        });
    }

    // ── 2. photo-ml-mask-paint ──
    {
        let mut g = Graph::new_single();
        g.inputs.push(InputSlot {
            id: InputId(1),
            role: InputRole::Fixed { hash: mask_hash },
            decode: Default::default(),
        });
        let blank = push_node(
            &mut g,
            "image.blank",
            1,
            json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
            vec![],
            11,
            None,
        );
        let paint = push_node(
            &mut g,
            "mask.paint",
            1,
            json!({ "actions": [] }),
            vec![PortRef::Input { id: InputId(1) }],
            12,
            None,
        );
        let refine = push_node(
            &mut g,
            "mask.refine",
            1,
            json!({ "morph": 0, "feather": 4.0, "invert": false }),
            vec![PortRef::Node { id: paint }],
            13,
            None,
        );
        let blend = push_node(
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
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: refine },
            ],
            14,
            None,
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        let edit: EditFn = Arc::new(move |i| Edit::AppendItems {
            node: paint,
            field: "actions".into(),
            items: vec![ml_mask_paint_stroke(w, h, i)],
        });
        cases.push(MlCase {
            case: "photo-ml-mask-paint",
            item: "24MP ML マスクブラシ修正（mask.paint 64px 追記＋refine＋合成）",
            note: "ML 固定マスク下流の Preview::FullOnly 差分 apply_appended＋Downscale 変更タイル短絡",
            graph: g,
            focus: paint,
            extra_inputs: vec![(InputId(1), mask_hash, ml_mask.clone())],
            edit,
            step_kind: StepKind::CommitStep,
            expect_max_misses: None,
        });
    }

    // ── 3. photo-ml-layer-move ──
    {
        let mut g = Graph::new_single();
        g.inputs.push(InputSlot {
            id: InputId(1),
            role: InputRole::Fixed { hash: mask_hash },
            decode: Default::default(),
        });
        let blank = push_node(
            &mut g,
            "image.blank",
            1,
            json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
            vec![],
            21,
            None,
        );
        let blend = push_node(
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
                PortRef::Input { id: InputId(0) },
                PortRef::Input { id: InputId(1) },
            ],
            22,
            None,
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        let step_px: i64 = if w >= 1000 { 8 } else { 4 };
        let edit: EditFn = Arc::new(move |i| {
            let k = step_k(i + 1) as i64;
            let dx = k * step_px;
            let dy = (k % 9) * step_px - 4 * step_px;
            Edit::SetParam {
                node: blend,
                key: "offset".into(),
                value: json!({ "x": dx, "y": dy }),
            }
        });
        cases.push(MlCase {
            case: "photo-ml-layer-move",
            item: "24MP ML 背景削除済み被写体レイヤー移動（offset ドラッグ）",
            note: "ML 固定マスク・被写体・透明下地を完全キャッシュ保持し layer.blend 1 ノードのみ再合成（misses <= 1）",
            graph: g,
            focus: blend,
            extra_inputs: vec![(InputId(1), mask_hash, ml_mask.clone())],
            edit,
            step_kind: StepKind::Preview,
            expect_max_misses: Some(1),
        });
    }

    // ── 4. photo-ml-new-bg-adjust ──
    {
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
        let bg_tone = push_node(
            &mut g,
            "adjust.tone",
            1,
            json!({ "contrast": 0.0, "highlights": -8.0, "shadows": 10.0 }),
            vec![PortRef::Input { id: InputId(2) }],
            31,
            None,
        );
        let refine = push_node(
            &mut g,
            "mask.refine",
            1,
            json!({ "morph": 0, "feather": 6.0, "invert": false }),
            vec![PortRef::Input { id: InputId(1) }],
            32,
            None,
        );
        let blend = push_node(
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
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: refine },
            ],
            33,
            None,
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        let edit: EditFn = Arc::new(move |i| {
            let k = step_k(i + 1) as f64;
            Edit::SetParam {
                node: bg_tone,
                key: "contrast".into(),
                value: json!(1.0 + k * 0.9),
            }
        });
        cases.push(MlCase {
            case: "photo-ml-new-bg-adjust",
            item: "24MP 差し替え背景のトーン調整（ML マスクブランチキャッシュ保持）",
            note: "背景側 adjust.tone のみ編集し、被写体＋ML マスク＋mask.refine 再計算 0 回（misses <= 2）",
            graph: g,
            focus: bg_tone,
            extra_inputs: vec![
                (InputId(1), mask_hash, ml_mask.clone()),
                (InputId(2), repl_bg_hash, repl_bg),
            ],
            edit,
            step_kind: StepKind::Preview,
            expect_max_misses: Some(2),
        });
    }

    // ── 5. photo-ml-subject-adjust ──
    {
        let mut g = Graph::new_single();
        g.inputs.push(InputSlot {
            id: InputId(1),
            role: InputRole::Fixed { hash: mask_hash },
            decode: Default::default(),
        });
        let blank = push_node(
            &mut g,
            "image.blank",
            1,
            json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
            vec![],
            41,
            None,
        );
        let curves = push_node(
            &mut g,
            "adjust.curves",
            1,
            json!({ "master": [[0.0, 0.0], [0.25, 0.25], [0.75, 0.75], [1.0, 1.0]] }),
            vec![PortRef::Input { id: InputId(0) }],
            42,
            None,
        );
        let refine = push_node(
            &mut g,
            "mask.refine",
            1,
            json!({ "morph": 0, "feather": 6.0, "invert": false }),
            vec![PortRef::Input { id: InputId(1) }],
            43,
            None,
        );
        let blend = push_node(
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
                PortRef::Node { id: refine },
            ],
            44,
            None,
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        let edit: EditFn = Arc::new(move |i| {
            let k = step_k(i + 1) as f64;
            let y1 = (0.06 + k * 0.0042).clamp(0.05, 0.42);
            let y2 = (0.94 - k * 0.0042).clamp(0.58, 0.95);
            Edit::SetParam {
                node: curves,
                key: "master".into(),
                value: json!([[0.0, 0.0], [0.25, y1], [0.75, y2], [1.0, 1.0]]),
            }
        });
        cases.push(MlCase {
            case: "photo-ml-subject-adjust",
            item: "24MP ML マスク付き被写体のトーンカーブ調整（マスク保持）",
            note: "被写体側 adjust.curves のみ編集し、透明下地＋ML マスク＋mask.refine 再計算 0 回（misses <= 2）",
            graph: g,
            focus: curves,
            extra_inputs: vec![(InputId(1), mask_hash, ml_mask.clone())],
            edit,
            step_kind: StepKind::Preview,
            expect_max_misses: Some(2),
        });
    }

    // ── 6. photo-ml-layers10-top ──
    {
        let mut g = Graph::new_single();
        g.inputs.push(InputSlot {
            id: InputId(1),
            role: InputRole::Fixed { hash: mask_hash },
            decode: Default::default(),
        });
        g.inputs.push(InputSlot {
            id: InputId(2),
            role: InputRole::Fixed { hash: overlay_hash },
            decode: Default::default(),
        });
        let mut spine = PortRef::Input { id: InputId(0) };
        for i in 0..8 {
            let ox = ((i64::from(w) / 12) * (i as i64 + 1)).min(i64::from(w).saturating_sub(8));
            let oy =
                ((i64::from(h) / 14) * ((i % 5) as i64 + 1)).min(i64::from(h).saturating_sub(8));
            let b = push_node(
                &mut g,
                "layer.blend",
                2,
                json!({
                    "mode": if i % 3 == 0 { "multiply" } else if i % 3 == 1 { "screen" } else { "normal" },
                    "opacity": 0.72,
                    "offset": { "x": ox, "y": oy },
                    "composite": "over"
                }),
                vec![spine, PortRef::Input { id: InputId(2) }],
                50 + i as u64,
                None,
            );
            spine = PortRef::Node { id: b };
        }
        // 最上層（10 層目）：露出調整済み被写体＋ML 固定マスク＋mask.refine
        let top_subject = push_node(
            &mut g,
            "adjust.exposure",
            1,
            json!({ "ev": 0.85 }),
            vec![PortRef::Input { id: InputId(0) }],
            60,
            None,
        );
        let top_refine = push_node(
            &mut g,
            "mask.refine",
            1,
            json!({ "morph": 0, "feather": 0.0, "invert": false }),
            vec![PortRef::Input { id: InputId(1) }],
            61,
            None,
        );
        let top_blend = push_node(
            &mut g,
            "layer.blend",
            2,
            json!({
                "mode": "normal",
                "opacity": 0.30,
                "offset": { "x": 0, "y": 0 },
                "composite": "over"
            }),
            vec![
                spine,
                PortRef::Node { id: top_subject },
                PortRef::Node { id: top_refine },
            ],
            62,
            None,
        );
        g.outputs[0].from = PortRef::Node { id: top_blend };
        let scale_f = if w >= 1000 { 1.0 } else { 1.2 };
        let edit: EditFn = Arc::new(move |i| {
            let k = step_k(i + 1) as f64;
            let feather = (1.5 + k * 1.05 * scale_f).clamp(1.0, 110.0);
            let opacity = (0.32 + k * 0.0082).clamp(0.32, 0.99);
            Edit::SetMultiParams {
                updates: vec![
                    NodeParamUpdate {
                        node: top_refine,
                        key: "feather".into(),
                        value: json!(feather),
                    },
                    NodeParamUpdate {
                        node: top_blend,
                        key: "opacity".into(),
                        value: json!(opacity),
                    },
                ],
            }
        });
        cases.push(MlCase {
            case: "photo-ml-layers10-top",
            item: "24MP 10 層最上段 ML マスク付きレイヤー編集（下層メインチェーン保持）",
            note: "下層 8 層メインチェーン＋被写体＋ML マスクをキャッシュピン保持し最上段 2 ノードのみ再計算（misses <= 2）",
            graph: g,
            focus: top_refine,
            extra_inputs: vec![
                (InputId(1), mask_hash, ml_mask),
                (InputId(2), overlay_hash, overlay_img),
            ],
            edit,
            step_kind: StepKind::Preview,
            expect_max_misses: Some(2),
        });
    }

    Ok(cases)
}

fn open_editor_for_case<'r>(
    rt: &'r kura_core::edit::EngineRuntime,
    photo_val: &Value,
    source: Digest,
    tc: &MlCase,
) -> Result<Editor<'r>, EngineError> {
    let mut inputs = BTreeMap::new();
    inputs.insert(
        InputId(0),
        FingerprintedInput::new(photo_val.clone(), source)?,
    );
    for (id, hash, val) in &tc.extra_inputs {
        inputs.insert(*id, FingerprintedInput::new(val.clone(), *hash)?);
    }
    Editor::open_multi(rt, &tc.graph, inputs, tc.focus, PHOTO_LEVEL)
}

/// M26 機械学習マスク編集のベンチ（NFR-11・NFR-16）。
pub(super) fn bench(ctx: &mut Ctx, check: bool) -> Result<(), String> {
    let timed = ctx.wants(11);
    let photo = ctx.photo()?.clone();
    let photo_note = if ctx.opts.quick {
        format!("{}（--quick）", photo.label)
    } else {
        photo.label.clone()
    };
    let (w, h) = match &photo.value {
        Value::Image(im) => (im.px.width(), im.px.height()),
        _ => return Err("写真が画像ではありません".into()),
    };
    let source = Digest([0x26; 32]);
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
                && max_misses > limit
            {
                return Err(format!(
                    "{}: キャッシュミス回数が期待上限を超えました (max_misses={max_misses} > {limit})",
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

    /// M26 段 5：全 6 ケースの空振り 0 件（初期出力・全スイープ出力がすべて一意）・
    /// 縮小レベル 2 適用（フォールバック 0）・下層／マスクキャッシュピン保持（`misses <= 上限`）・
    /// エディタ等倍⇔一括 1T 1 ビット一致を常時検証する。
    #[test]
    fn ml_bench_cases_are_unique_and_hit_fast_paths() {
        let w = 240u32;
        let h = 160u32;
        let photo = InputGen::Photo { w, h, seed: 2600 }.generate().unwrap();
        let source = Digest([0x26; 32]);
        let rt = runtime(2, 2, Some(256 << 20)).unwrap();
        let cases = build_cases(w, h).unwrap();
        assert_eq!(cases.len(), 6);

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
                        r.rendered.stats.misses <= limit,
                        "{}: misses={} > {limit} (step={i})",
                        tc.case,
                        r.rendered.stats.misses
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

    /// `--quick --only 11,16 --group ml` が debug でも通り、全 6 ケースの NFR-11・NFR-16 が記録される。
    #[test]
    fn quick_m26_ml_bench_runs() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("m26.json");
        let args: Vec<String> = [
            "--quick",
            "--only",
            "11,16",
            "--group",
            "ml",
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
            "photo-ml-bg-remove-refine",
            "photo-ml-mask-paint",
            "photo-ml-layer-move",
            "photo-ml-new-bg-adjust",
            "photo-ml-subject-adjust",
            "photo-ml-layers10-top",
        ] {
            assert!(
                records.iter().any(|r| r["nfr"] == 11 && r["case"] == case),
                "NFR-11 の記録 {case} がありません"
            );
            assert!(
                records.iter().any(|r| r["nfr"] == 16 && r["case"] == case),
                "NFR-16 の記録 {case} がありません"
            );
        }
    }
}
