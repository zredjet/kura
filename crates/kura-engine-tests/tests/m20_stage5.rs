//! M20 段 5 受け入れテスト（docs/editing.md §20.5・§17 E67）：
//! - 既存線形 3 操作（`AddNode`/`RemoveNode`/`MoveNode`）のメインチェーン互換とダイヤモンド安全検査
//! - 最小 DAG 構造の編集操作（`InsertSubgraph`/`RemoveSubgraph`/`RewireNode`/`AddInput`/`RemoveUnusedInputs`）
//! - 1 回の Undo/Redo・差分計画（`compile_snapshot`）の `Arc<SNode>` / `Arc<PlannedNode>` 共有・不正操作の無汚染拒否

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;

use kura_engine::doc::{
    DecodeOptions, Graph, InputId, InputRole, InputSlot, MAX_USER_NODE_ID, NodeId, OutputId,
    PortRef,
};
use kura_engine::geom::IPoint;
use kura_engine::paint::{Blend, Brush, BrushShape, PaintAction, PaintColor, PointList, Tool};
use kura_engine::render::cache::{FingerprintedInput, NodeCache, RenderOptions};
use kura_engine::render::{Engine, InputValue};
use kura_engine::session::{
    CommitMode, Edit, EditSession, HistoryLimits, SubgraphNode, SubgraphPort, SubgraphSplice,
};
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster};
use kura_engine::{Digest, EngineError, IssueCode, Issues, Limits, NoMonitor, Value};
use serde_json::json;

fn engine() -> Engine {
    Engine::new().unwrap()
}

fn make_image(w: u32, h: u32, fmt: PixelFormat, seed: u8) -> Value {
    let px = Raster::from_tile_fn(w, h, fmt, None, &NoMonitor, |r, out| {
        let bpp = fmt.bytes_per_pixel();
        for dy in 0..r.h {
            let y = (r.y + i64::from(dy)) as u32;
            for dx in 0..r.w {
                let x = (r.x + i64::from(dx)) as u32;
                let off = (dy * r.w + dx) as usize * bpp;
                let rv = ((x * 255 / w.max(1)) as u8).wrapping_add(seed);
                let gv = ((y * 255 / h.max(1)) as u8).wrapping_add(seed.wrapping_mul(5));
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
                        out[off + 3] = 255;
                    }
                    PixelFormat::Gray8 => {
                        out[off] = rv;
                    }
                    _ => unreachable!("unused format"),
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

fn gray_stroke(pts: &[(i64, i64)], size: u8, v: u8) -> PaintAction {
    stroke(pts, size, [v, v, v, 255])
}

fn invalid_code(e: &EngineError) -> Option<IssueCode> {
    match e {
        EngineError::Invalid(Issues(issues)) => issues.first().map(|i| i.code),
        _ => None,
    }
}

fn render_digest(engine: &Engine, g: &Graph, vals: &BTreeMap<InputId, InputValue>) -> Digest {
    let shapes = vals.iter().map(|(&id, v)| (id, v.value.shape())).collect();
    let plan = engine.compile(g, &shapes).unwrap();
    engine.render(&plan, vals, &NoMonitor).unwrap().outputs[0].digest
}

fn node_ids(g: &Graph) -> Vec<NodeId> {
    g.nodes.iter().map(|n| n.id).collect()
}

/// E67-1：レイヤーブランチの `InsertSubgraph` → ブランチ上の `AppendItems`/`SetParam` →
/// メインチェーンへの既存線形 `AddNode`/`MoveNode`/`RemoveNode` → マスクの `NodeInput` 追加と `RewireNode` 着脱 →
/// メインチェーン `MoveNode` によるレイヤー順入れ替え（DFS 順維持）。
#[test]
fn e67_layer_branch_insert_edit_backbone_and_layer_reorder() {
    let engine = engine();
    let bg = make_image(64, 48, PixelFormat::Rgba8, 17);
    let plain_in = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: bg.clone(),
            source: Digest([1; 32]),
        },
    )]);
    let fin_in = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(bg.clone(), Digest([1; 32])).unwrap(),
    )]);
    let shapes = BTreeMap::from([(InputId(0), bg.shape())]);

    let mut g0 = Graph::new_single();
    let exp = g0
        .push_linear("adjust.exposure", 1, json!({ "ev": 0.2 }), 1)
        .unwrap();
    let mut sess =
        EditSession::open(&engine, &g0, Digest([9; 32]), HistoryLimits::default()).unwrap();

    // 1. レイヤー 1（blank -> paint -> layer.blend）を 1 操作で Output(0) へ挿入
    let c1 = sess
        .commit(
            &engine,
            Edit::InsertSubgraph {
                nodes: vec![
                    SubgraphNode {
                        op: "image.blank".into(),
                        v: 1,
                        params: json!({ "width": 64, "height": 48, "format": "rgba8" }),
                        inputs: Vec::new(),
                        seed: Some(10),
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "paint.actions".into(),
                        v: 1,
                        params: json!({ "actions": [stroke(&[(4, 4), (20, 20)], 4, [240, 40, 40, 255])] }),
                        inputs: vec![SubgraphPort::New { index: 0 }],
                        seed: Some(11),
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "layer.blend".into(),
                        v: 1,
                        params: json!({ "mode": "normal", "opacity": 0.8 }),
                        inputs: vec![
                            SubgraphPort::Node { id: exp },
                            SubgraphPort::New { index: 1 },
                        ],
                        seed: Some(12),
                        enabled: true,
                    },
                ],
                splice: Some(SubgraphSplice::Output {
                    output: OutputId(0),
                    new_index: 2,
                }),
            },
            CommitMode::Step,
        )
        .unwrap();
    assert!(!c1.noop);
    let blend1 = c1.created.unwrap();
    let blank1 = NodeId(blend1.0 - 2);
    let paint1 = NodeId(blend1.0 - 1);
    assert_eq!(
        node_ids(&sess.head().to_graph()),
        vec![exp, blank1, paint1, blend1],
        "DFS トポロジ順（メインチェーン exp → ブランチ blank1, paint1 → 合流 blend1）に並ぶこと"
    );

    // 2. ブランチのノードへ AppendItems / SetParam を適用し、compile_snapshot + render_cached == compile + render を確認
    let prev_plan = engine.compile_snapshot(sess.head(), &shapes, None).unwrap();
    sess.commit(
        &engine,
        Edit::AppendItems {
            node: paint1,
            field: "actions".into(),
            items: vec![json!(stroke(&[(10, 10), (30, 12)], 3, [20, 220, 60, 255]))],
        },
        CommitMode::Step,
    )
    .unwrap();
    sess.commit(
        &engine,
        Edit::SetParam {
            node: blend1,
            key: "opacity".into(),
            value: json!(0.65),
        },
        CommitMode::Step,
    )
    .unwrap();
    let cur_plan = engine
        .compile_snapshot(sess.head(), &shapes, Some(&prev_plan))
        .unwrap();
    let mut cache = NodeCache::new(16 << 20);
    let cached = engine
        .render_cached(
            &cur_plan,
            &fin_in,
            &mut cache,
            &RenderOptions {
                digests: true,
                focus: Some(paint1),
                verify_hits: true,
            },
            &NoMonitor,
        )
        .unwrap();
    assert_eq!(
        cached.outputs[0].digest.unwrap(),
        render_digest(&engine, &sess.head().to_graph(), &plain_in)
    );

    // 3. ブランチがある文書のまま、メインチェーンへ既存線形 AddNode / MoveNode / RemoveNode を実行
    let before_backbone = sess.head().clone();
    let flip = sess
        .commit(
            &engine,
            Edit::AddNode {
                at: 0,
                op: "image.flip".into(),
                v: 1,
                params: json!({ "axis": "horizontal" }),
                seed: Some(20),
                extra_inputs: Vec::new(),
            },
            CommitMode::Step,
        )
        .unwrap()
        .created
        .unwrap();
    assert_eq!(
        node_ids(&sess.head().to_graph()),
        vec![flip, exp, blank1, paint1, blend1]
    );
    assert!(
        sess.head().shares_node(&before_backbone, paint1),
        "メインチェーン AddNode でブランチの paint1 は Arc 共有のまま"
    );

    // MoveNode で blend1（ブランチ付き）をメインチェーンの先頭（index 0: flip の前）へ動かす → ブランチも合流直前へ移動！
    sess.commit(
        &engine,
        Edit::MoveNode {
            node: blend1,
            to: 0,
        },
        CommitMode::Step,
    )
    .unwrap();
    assert_eq!(
        node_ids(&sess.head().to_graph()),
        vec![blank1, paint1, blend1, flip, exp],
        "MoveNode で blend1 と一緒にブランチ（blank1, paint1）が合流直前の DFS 順で移動する"
    );
    assert!(sess.head().shares_node(&before_backbone, paint1));
    assert_eq!(
        sess.head().node(blend1).unwrap().inputs,
        &[
            PortRef::Input { id: InputId(0) },
            PortRef::Node { id: paint1 }
        ]
    );

    // RemoveNode でメインチェーンの flip を消す
    sess.commit(&engine, Edit::RemoveNode { node: flip }, CommitMode::Step)
        .unwrap();
    assert_eq!(
        node_ids(&sess.head().to_graph()),
        vec![blank1, paint1, blend1, exp]
    );

    // 4. 既存 blend1 の任意ポート 2（mask）へマスクブランチを NodeInput splice で 1 操作追加
    let mask_paint = sess
        .commit(
            &engine,
            Edit::InsertSubgraph {
                nodes: vec![
                    SubgraphNode {
                        op: "image.blank".into(),
                        v: 1,
                        params: json!({ "width": 64, "height": 48, "format": "gray8", "color": [0, 0, 0, 255] }),
                        inputs: Vec::new(),
                        seed: Some(30),
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "paint.actions".into(),
                        v: 1,
                        params: json!({ "actions": [gray_stroke(&[(0, 0), (30, 30)], 8, 255)] }),
                        inputs: vec![SubgraphPort::New { index: 0 }],
                        seed: Some(31),
                        enabled: true,
                    },
                ],
                splice: Some(SubgraphSplice::NodeInput {
                    node: blend1,
                    input_index: 2,
                    new_index: 1,
                }),
            },
            CommitMode::Step,
        )
        .unwrap()
        .created
        .unwrap();
    let mask_blank = NodeId(mask_paint.0 - 1);
    assert_eq!(
        sess.head().node(blend1).unwrap().inputs,
        &[
            PortRef::Input { id: InputId(0) },
            PortRef::Node { id: paint1 },
            PortRef::Node { id: mask_paint },
        ]
    );
    let with_mask_digest = render_digest(&engine, &sess.head().to_graph(), &plain_in);

    // RewireNode 同じ入力は noop
    let noop = sess
        .commit(
            &engine,
            Edit::RewireNode {
                node: blend1,
                inputs: vec![
                    PortRef::Input { id: InputId(0) },
                    PortRef::Node { id: paint1 },
                    PortRef::Node { id: mask_paint },
                ],
            },
            CommitMode::Step,
        )
        .unwrap();
    assert!(noop.noop);

    // RewireNode でマスクを外し、描画結果が変わることを確認して再接続すると一致する
    sess.commit(
        &engine,
        Edit::RewireNode {
            node: blend1,
            inputs: vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: paint1 },
            ],
        },
        CommitMode::Step,
    )
    .unwrap();
    let without_mask_digest = render_digest(&engine, &sess.head().to_graph(), &plain_in);
    assert_ne!(with_mask_digest, without_mask_digest);

    sess.commit(
        &engine,
        Edit::RewireNode {
            node: blend1,
            inputs: vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: paint1 },
                PortRef::Node { id: mask_paint },
            ],
        },
        CommitMode::Step,
    )
    .unwrap();
    assert_eq!(
        render_digest(&engine, &sess.head().to_graph(), &plain_in),
        with_mask_digest
    );
    // マスクブランチも DFS 順で blend1 の直前にある
    let ids = node_ids(&sess.head().to_graph());
    assert!(
        ids.iter().position(|&x| x == mask_blank).unwrap()
            < ids.iter().position(|&x| x == mask_paint).unwrap()
    );
    assert!(
        ids.iter().position(|&x| x == mask_paint).unwrap()
            < ids.iter().position(|&x| x == blend1).unwrap()
    );

    // 5. レイヤー 2 を末尾に足し、MoveNode でレイヤー 1 と順番を入れ替える
    let blend2 = sess
        .commit(
            &engine,
            Edit::InsertSubgraph {
                nodes: vec![
                    SubgraphNode {
                        op: "image.blank".into(),
                        v: 1,
                        params: json!({
                            "width": 64,
                            "height": 48,
                            "format": "rgba8",
                            "color": [30, 80, 240, 200]
                        }),
                        inputs: Vec::new(),
                        seed: Some(40),
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "layer.blend".into(),
                        v: 1,
                        params: json!({ "mode": "normal", "opacity": 0.5 }),
                        inputs: vec![
                            SubgraphPort::Node { id: exp },
                            SubgraphPort::New { index: 0 },
                        ],
                        seed: Some(41),
                        enabled: true,
                    },
                ],
                splice: Some(SubgraphSplice::Output {
                    output: OutputId(0),
                    new_index: 1,
                }),
            },
            CommitMode::Step,
        )
        .unwrap()
        .created
        .unwrap();
    let order_before = render_digest(&engine, &sess.head().to_graph(), &plain_in);
    // メインチェーンは [blend1, exp, blend2] → blend2 を先頭（index 0）へ移動
    sess.commit(
        &engine,
        Edit::MoveNode {
            node: blend2,
            to: 0,
        },
        CommitMode::Step,
    )
    .unwrap();
    let order_after = render_digest(&engine, &sess.head().to_graph(), &plain_in);
    assert_ne!(order_before, order_after);
    // Undo で元に戻る
    sess.undo().unwrap();
    assert_eq!(
        render_digest(&engine, &sess.head().to_graph(), &plain_in),
        order_before
    );
}

/// E67-2：M21 マスク付き調整ダイヤモンドの 1 操作挿入・1 回の Undo・分岐点保護・`RemoveSubgraph` による
/// 共有メインチェーン・共有ブランチ・無関係ノードを壊さないプライベート上流枝の一括削除。
#[test]
fn e67_m21_masked_adjustment_diamond_insert_undo_and_remove_subgraph() {
    let engine = engine();
    let bg = make_image(64, 48, PixelFormat::Rgba8, 29);
    let plain_in = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: bg.clone(),
            source: Digest([2; 32]),
        },
    )]);

    let mut g0 = Graph::new_single();
    let spine_exp = g0
        .push_linear("adjust.exposure", 1, json!({ "ev": 0.15 }), 1)
        .unwrap();
    let tail_flip = g0
        .push_linear("image.flip", 1, json!({ "axis": "vertical" }), 2)
        .unwrap();
    let mut sess =
        EditSession::open(&engine, &g0, Digest([9; 32]), HistoryLimits::default()).unwrap();

    // 無関係な独立ノード（splice: None）を 1 つ置いておき、後で RemoveSubgraph が巻き込まないことも確認する
    let detached = sess
        .commit(
            &engine,
            Edit::InsertSubgraph {
                nodes: vec![SubgraphNode {
                    op: "image.blank".into(),
                    v: 1,
                    params: json!({ "width": 8, "height": 8, "format": "gray8", "color": [0, 0, 0, 255] }),
                    inputs: Vec::new(),
                    seed: Some(99),
                    enabled: true,
                }],
                splice: None,
            },
            CommitMode::Step,
        )
        .unwrap()
        .created
        .unwrap();
    let before_diamond_json = sess.head().to_canonical_json().unwrap();
    let before_diamond_digest = render_digest(&engine, &sess.head().to_graph(), &plain_in);

    // M21 ダイヤモンドを spine_exp と tail_flip の間へ 1 操作で差し込む（ReplaceConsumers 経路）
    let blend = sess
        .commit(
            &engine,
            Edit::InsertSubgraph {
                nodes: vec![
                    SubgraphNode {
                        op: "adjust.tone".into(),
                        v: 1,
                        params: json!({ "contrast": 35.0, "highlights": -20.0, "shadows": 25.0 }),
                        inputs: vec![SubgraphPort::Node { id: spine_exp }],
                        seed: Some(100),
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "image.blank".into(),
                        v: 1,
                        params: json!({ "width": 64, "height": 48, "format": "gray8", "color": [0, 0, 0, 255] }),
                        inputs: Vec::new(),
                        seed: Some(101),
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "paint.actions".into(),
                        v: 1,
                        params: json!({ "actions": [gray_stroke(&[(8, 8), (50, 36)], 12, 255)] }),
                        inputs: vec![SubgraphPort::New { index: 1 }],
                        seed: Some(102),
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "layer.blend".into(),
                        v: 1,
                        params: json!({ "mode": "normal", "opacity": 0.9 }),
                        inputs: vec![
                            SubgraphPort::Node { id: spine_exp },
                            SubgraphPort::New { index: 0 },
                            SubgraphPort::New { index: 2 },
                        ],
                        seed: Some(103),
                        enabled: true,
                    },
                ],
                splice: Some(SubgraphSplice::ReplaceConsumers {
                    port: PortRef::Node { id: spine_exp },
                    new_index: 3,
                }),
            },
            CommitMode::Step,
        )
        .unwrap()
        .created
        .unwrap();
    let tone = NodeId(blend.0 - 3);
    let mask_blank = NodeId(blend.0 - 2);
    let mask_paint = NodeId(blend.0 - 1);
    let diamond_json = sess.head().to_canonical_json().unwrap();
    let diamond_digest = render_digest(&engine, &sess.head().to_graph(), &plain_in);
    assert_ne!(diamond_digest, before_diamond_digest);

    // 1 回 Undo で完全に元へ、Redo でダイヤモンドへ戻る
    sess.undo().unwrap();
    assert_eq!(
        sess.head().to_canonical_json().unwrap(),
        before_diamond_json
    );
    assert_eq!(
        render_digest(&engine, &sess.head().to_graph(), &plain_in),
        before_diamond_digest
    );
    sess.redo().unwrap();
    assert_eq!(sess.head().to_canonical_json().unwrap(), diamond_json);

    // 非 BackboneUnit 共有分岐点 spine_exp の保護（M21 §21.4 で単一 BackboneUnit は一般化済み、
    // 複数レイヤーから共有される分岐点は従来どおり RemoveNode も MoveNode も BadGraph で無汚染拒否）
    sess.commit(
        &engine,
        Edit::InsertSubgraph {
            nodes: vec![
                SubgraphNode {
                    op: "adjust.exposure".into(),
                    v: 1,
                    params: json!({ "ev": -0.1 }),
                    inputs: vec![SubgraphPort::Node { id: spine_exp }],
                    seed: Some(150),
                    enabled: true,
                },
                SubgraphNode {
                    op: "layer.blend".into(),
                    v: 1,
                    params: json!({ "mode": "normal", "opacity": 0.4 }),
                    inputs: vec![
                        SubgraphPort::Node { id: tail_flip },
                        SubgraphPort::New { index: 0 },
                    ],
                    seed: Some(151),
                    enabled: true,
                },
            ],
            splice: Some(SubgraphSplice::Output {
                output: OutputId(0),
                new_index: 1,
            }),
        },
        CommitMode::Step,
    )
    .unwrap();
    let shared_json = sess.head().to_canonical_json().unwrap();
    let err_rm = sess
        .commit(
            &engine,
            Edit::RemoveNode { node: spine_exp },
            CommitMode::Step,
        )
        .unwrap_err();
    assert_eq!(invalid_code(&err_rm), Some(IssueCode::BadGraph));
    let err_mv = sess
        .commit(
            &engine,
            Edit::MoveNode {
                node: spine_exp,
                to: 2,
            },
            CommitMode::Step,
        )
        .unwrap_err();
    assert_eq!(invalid_code(&err_mv), Some(IssueCode::BadGraph));
    assert_eq!(sess.head().to_canonical_json().unwrap(), shared_json);
    sess.undo().unwrap();
    assert_eq!(sess.head().to_canonical_json().unwrap(), diamond_json);

    // RemoveSubgraph でダイヤモンド（blend + tone + mask_paint + mask_blank）を 1 操作で削除：
    // 共有メインチェーン spine_exp・下流 tail_flip・無関係な detached はそのまま残る！
    let before_rm = sess.head().clone();
    sess.commit(
        &engine,
        Edit::RemoveSubgraph {
            node: blend,
            replacement: Some(PortRef::Node { id: spine_exp }),
        },
        CommitMode::Step,
    )
    .unwrap();
    let after_ids = node_ids(&sess.head().to_graph());
    assert!(
        after_ids.contains(&spine_exp),
        "共有メインチェーン spine_exp は残る"
    );
    assert!(after_ids.contains(&tail_flip), "下流 tail_flip は残る");
    assert!(
        after_ids.contains(&detached),
        "無関係な detached ノードは巻き込まない"
    );
    for gone in [blend, tone, mask_blank, mask_paint] {
        assert!(
            !after_ids.contains(&gone),
            "プライベートブランチ {gone:?} は回収される"
        );
    }
    assert_eq!(
        sess.head().node(tail_flip).unwrap().inputs,
        &[PortRef::Node { id: spine_exp }]
    );
    assert_eq!(
        render_digest(&engine, &sess.head().to_graph(), &plain_in),
        before_diamond_digest
    );
    // 1 回 Undo で全 4 ノードがそのまま復元される（Arc 共有）
    sess.undo().unwrap();
    assert_eq!(sess.head().to_canonical_json().unwrap(), diamond_json);
    assert!(sess.head().shares_node(&before_rm, mask_paint));

    // 2 つの layer.blend が同じブランチノードを共有しているとき、片方を RemoveSubgraph しても共有ブランチは消さない
    let shared_branch = sess
        .commit(
            &engine,
            Edit::InsertSubgraph {
                nodes: vec![
                    SubgraphNode {
                        op: "image.blank".into(),
                        v: 1,
                        params: json!({ "width": 64, "height": 48, "format": "rgba8", "color": [10, 200, 30, 128] }),
                        inputs: Vec::new(),
                        seed: Some(200),
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "adjust.exposure".into(),
                        v: 1,
                        params: json!({ "ev": 0.1 }),
                        inputs: vec![SubgraphPort::New { index: 0 }],
                        seed: Some(201),
                        enabled: true,
                    },
                ],
                splice: None,
            },
            CommitMode::Step,
        )
        .unwrap()
        .created
        .unwrap();
    let shared_blank = NodeId(shared_branch.0 - 1);
    let blend_a = sess
        .commit(
            &engine,
            Edit::InsertSubgraph {
                nodes: vec![SubgraphNode {
                    op: "layer.blend".into(),
                    v: 1,
                    params: json!({ "mode": "normal", "opacity": 0.5 }),
                    inputs: vec![
                        SubgraphPort::Node { id: tail_flip },
                        SubgraphPort::Node { id: shared_branch },
                    ],
                    seed: Some(202),
                    enabled: true,
                }],
                splice: Some(SubgraphSplice::Output {
                    output: OutputId(0),
                    new_index: 0,
                }),
            },
            CommitMode::Step,
        )
        .unwrap()
        .created
        .unwrap();
    let blend_b = sess
        .commit(
            &engine,
            Edit::InsertSubgraph {
                nodes: vec![SubgraphNode {
                    op: "layer.blend".into(),
                    v: 1,
                    params: json!({ "mode": "normal", "opacity": 0.4 }),
                    inputs: vec![
                        SubgraphPort::Node { id: blend_a },
                        SubgraphPort::Node { id: shared_branch },
                    ],
                    seed: Some(203),
                    enabled: true,
                }],
                splice: Some(SubgraphSplice::Output {
                    output: OutputId(0),
                    new_index: 0,
                }),
            },
            CommitMode::Step,
        )
        .unwrap()
        .created
        .unwrap();
    // blend_a を消しても blend_b が shared_branch を参照しているので shared_branch / shared_blank は残る
    sess.commit(
        &engine,
        Edit::RemoveSubgraph {
            node: blend_a,
            replacement: Some(PortRef::Node { id: tail_flip }),
        },
        CommitMode::Step,
    )
    .unwrap();
    let remaining = node_ids(&sess.head().to_graph());
    assert!(!remaining.contains(&blend_a));
    assert!(remaining.contains(&blend_b));
    assert!(
        remaining.contains(&shared_branch),
        "他レイヤーから参照中の共有ブランチは消さない"
    );
    assert!(
        remaining.contains(&shared_blank),
        "共有ブランチの祖先も消さない"
    );
    // 次に blend_b も消すと初めて shared_branch と shared_blank が一括回収される
    sess.commit(
        &engine,
        Edit::RemoveSubgraph {
            node: blend_b,
            replacement: Some(PortRef::Node { id: tail_flip }),
        },
        CommitMode::Step,
    )
    .unwrap();
    let remaining2 = node_ids(&sess.head().to_graph());
    assert!(!remaining2.contains(&blend_b));
    assert!(!remaining2.contains(&shared_branch));
    assert!(!remaining2.contains(&shared_blank));
}

/// E67-3：`AddInput`（新規・再利用 noop・preview→commit_preview）・`RemoveUnusedInputs`（`Primary` 絶対保護・noop）・
/// Undo/Redo での `InputId`・`InputSlot` 完全復元。
#[test]
fn e67_fixed_inputs_add_reuse_remove_unused_and_undo_redo() {
    let engine = engine();
    let mut sess = EditSession::open(
        &engine,
        &Graph::new_single(),
        Digest([1; 32]),
        HistoryLimits::default(),
    )
    .unwrap();

    let role1 = InputRole::Fixed {
        hash: Digest([0x11; 32]),
    };
    let role2 = InputRole::Fixed {
        hash: Digest([0x22; 32]),
    };

    // 1. AddInput（新規）
    let c1 = sess
        .commit(
            &engine,
            Edit::AddInput {
                role: role1.clone(),
                decode: DecodeOptions::default(),
                reuse_existing: false,
                promote_working_color_space: None,
            },
            CommitMode::Step,
        )
        .unwrap();
    assert!(!c1.noop);
    assert_eq!(c1.created, None);
    assert_eq!(c1.created_input, Some(InputId(1)));
    assert_eq!(
        sess.head().find_input(&role1, &DecodeOptions::default()),
        Some(InputId(1))
    );

    // 2. reuse_existing = true で既存ヒット → noop
    let reuse = sess
        .commit(
            &engine,
            Edit::AddInput {
                role: role1.clone(),
                decode: DecodeOptions::default(),
                reuse_existing: true,
                promote_working_color_space: None,
            },
            CommitMode::Step,
        )
        .unwrap();
    assert!(reuse.noop);
    assert_eq!(reuse.created_input, None);
    assert_eq!(sess.head().inputs().len(), 2);

    // 3. preview → commit_preview でも created_input を返す
    sess.preview(
        &engine,
        Edit::AddInput {
            role: role2.clone(),
            decode: DecodeOptions::default(),
            reuse_existing: true,
            promote_working_color_space: None,
        },
    )
    .unwrap();
    let c2 = sess.commit_preview(CommitMode::Step).unwrap();
    assert!(!c2.noop);
    assert_eq!(c2.created_input, Some(InputId(2)));
    assert_eq!(sess.head().inputs().len(), 3);

    // 4. InputId(1) だけを使う layer.blend を挿入し、RemoveUnusedInputs で未使用の InputId(2) だけ消す
    let blend = sess
        .commit(
            &engine,
            Edit::InsertSubgraph {
                nodes: vec![SubgraphNode {
                    op: "layer.blend".into(),
                    v: 1,
                    params: json!({ "mode": "normal", "opacity": 0.5 }),
                    inputs: vec![
                        SubgraphPort::Input { id: InputId(0) },
                        SubgraphPort::Input { id: InputId(1) },
                    ],
                    seed: Some(1),
                    enabled: true,
                }],
                splice: Some(SubgraphSplice::Output {
                    output: OutputId(0),
                    new_index: 0,
                }),
            },
            CommitMode::Step,
        )
        .unwrap()
        .created
        .unwrap();
    let before_clean: Vec<InputSlot> = sess.head().inputs().to_vec();
    let cleaned = sess
        .commit(&engine, Edit::RemoveUnusedInputs {}, CommitMode::Step)
        .unwrap();
    assert!(!cleaned.noop);
    assert_eq!(
        sess.head()
            .inputs()
            .iter()
            .map(|s| s.id)
            .collect::<Vec<_>>(),
        vec![InputId(0), InputId(1)]
    );
    // 2 回目は noop
    assert!(
        sess.commit(&engine, Edit::RemoveUnusedInputs {}, CommitMode::Step)
            .unwrap()
            .noop
    );

    // Undo/Redo で InputId(2) ごと 100% 復元
    sess.undo().unwrap();
    assert_eq!(sess.head().inputs(), before_clean.as_slice());
    sess.redo().unwrap();
    assert_eq!(
        sess.head()
            .inputs()
            .iter()
            .map(|s| s.id)
            .collect::<Vec<_>>(),
        vec![InputId(0), InputId(1)]
    );

    // 5. Output(0) を 0 入力 image.blank に差し替えて InputId(0) (Primary) も参照ゼロにしても Primary は絶対に消さない！
    sess.commit(
        &engine,
        Edit::InsertSubgraph {
            nodes: vec![SubgraphNode {
                op: "image.blank".into(),
                v: 1,
                params: json!({ "width": 16, "height": 16, "format": "rgba8" }),
                inputs: Vec::new(),
                seed: Some(2),
                enabled: true,
            }],
            splice: Some(SubgraphSplice::Output {
                output: OutputId(0),
                new_index: 0,
            }),
        },
        CommitMode::Step,
    )
    .unwrap();
    sess.commit(
        &engine,
        Edit::RemoveSubgraph {
            node: blend,
            replacement: None,
        },
        CommitMode::Step,
    )
    .unwrap();
    sess.commit(&engine, Edit::RemoveUnusedInputs {}, CommitMode::Step)
        .unwrap();
    assert_eq!(
        sess.head().inputs(),
        &[InputSlot {
            id: InputId(0),
            role: InputRole::Primary,
            decode: DecodeOptions::default(),
        }],
        "Primary 入力はどのノード・出力から参照されていなくても絶対に消さない"
    );

    // 6. InputId(u16::MAX) を持つ文書への AddInput は TooLarge で安全拒否
    let mut g_max_in = Graph::new_single();
    g_max_in.inputs.push(InputSlot {
        id: InputId(u16::MAX),
        role: InputRole::Fixed {
            hash: Digest([0xfe; 32]),
        },
        decode: DecodeOptions::default(),
    });
    let mut s_max_in = EditSession::open(
        &engine,
        &g_max_in,
        Digest([1; 32]),
        HistoryLimits::default(),
    )
    .unwrap();
    let err_max_in = s_max_in
        .commit(
            &engine,
            Edit::AddInput {
                role: InputRole::Fixed {
                    hash: Digest([0xff; 32]),
                },
                decode: DecodeOptions::default(),
                reuse_existing: false,
                promote_working_color_space: None,
            },
            CommitMode::Step,
        )
        .unwrap_err();
    assert_eq!(invalid_code(&err_max_in), Some(IssueCode::TooLarge));
}

/// E67-4：不正な DAG 操作（閉路・ブランチノードの RemoveNode/MoveNode・0 入力メインチェーン・Primary 追加・
/// 参照中ノードの replacement なし削除・MAX_USER_NODE_ID 超過・max_nodes 超過・型不一致 preview_if）が
/// 状態を 1 ビットも汚さずに拒否されること。
#[test]
fn e67_invalid_dag_edits_refused_without_corrupting_state() {
    let engine = engine();
    let bg = make_image(32, 32, PixelFormat::Rgba8, 7);
    let shapes = BTreeMap::from([(InputId(0), bg.shape())]);

    let mut g = Graph::new_single();
    let exp = g
        .push_linear("adjust.exposure", 1, json!({ "ev": 0.2 }), 1)
        .unwrap();
    let mut sess =
        EditSession::open(&engine, &g, Digest([1; 32]), HistoryLimits::default()).unwrap();
    let blend = sess
        .commit(
            &engine,
            Edit::InsertSubgraph {
                nodes: vec![
                    SubgraphNode {
                        op: "image.blank".into(),
                        v: 1,
                        params: json!({ "width": 32, "height": 32, "format": "rgba8" }),
                        inputs: Vec::new(),
                        seed: Some(2),
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "layer.blend".into(),
                        v: 1,
                        params: json!({ "mode": "normal", "opacity": 0.5 }),
                        inputs: vec![
                            SubgraphPort::Node { id: exp },
                            SubgraphPort::New { index: 0 },
                        ],
                        seed: Some(3),
                        enabled: true,
                    },
                ],
                splice: Some(SubgraphSplice::Output {
                    output: OutputId(0),
                    new_index: 1,
                }),
            },
            CommitMode::Step,
        )
        .unwrap()
        .created
        .unwrap();
    let blank = NodeId(blend.0 - 1);

    // 仮の値を 1 つ置いておき、後続の拒否で仮の値すら壊れないことも確認する
    sess.preview(
        &engine,
        Edit::SetParam {
            node: exp,
            key: "ev".into(),
            value: json!(0.5),
        },
    )
    .unwrap();
    let saved_state = (
        sess.head().to_canonical_json().unwrap(),
        sess.current().to_canonical_json().unwrap(),
        sess.rev(),
        sess.history_len(),
    );

    let bad_cases: Vec<(Edit, IssueCode)> = vec![
        // ブランチノードをメインチェーンの RemoveNode / MoveNode で触る
        (Edit::RemoveNode { node: blank }, IssueCode::BadGraph),
        (Edit::MoveNode { node: blank, to: 0 }, IssueCode::BadGraph),
        // RewireNode：自己参照・閉路・存在しないポート・無効 0 入力化
        (
            Edit::RewireNode {
                node: exp,
                inputs: vec![PortRef::Node { id: exp }],
            },
            IssueCode::BadGraph,
        ),
        (
            Edit::RewireNode {
                node: exp,
                inputs: vec![PortRef::Node { id: blend }],
            },
            IssueCode::BadGraph,
        ),
        (
            Edit::RewireNode {
                node: exp,
                inputs: vec![PortRef::Node { id: NodeId(999) }],
            },
            IssueCode::BadGraph,
        ),
        (
            Edit::RewireNode {
                node: exp,
                inputs: vec![PortRef::Input { id: InputId(9) }],
            },
            IssueCode::BadGraph,
        ),
        // InsertSubgraph：空・内部閉路・splice 閉路・未知操作・無効 0 入力
        (
            Edit::InsertSubgraph {
                nodes: Vec::new(),
                splice: None,
            },
            IssueCode::BadGraph,
        ),
        (
            Edit::InsertSubgraph {
                nodes: vec![
                    SubgraphNode {
                        op: "image.flip".into(),
                        v: 1,
                        params: json!({}),
                        inputs: vec![SubgraphPort::New { index: 1 }],
                        seed: None,
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "image.flip".into(),
                        v: 1,
                        params: json!({}),
                        inputs: vec![SubgraphPort::New { index: 0 }],
                        seed: None,
                        enabled: true,
                    },
                ],
                splice: None,
            },
            IssueCode::BadGraph,
        ),
        (
            Edit::InsertSubgraph {
                nodes: vec![SubgraphNode {
                    op: "image.flip".into(),
                    v: 1,
                    params: json!({}),
                    inputs: vec![SubgraphPort::Node { id: blend }],
                    seed: None,
                    enabled: true,
                }],
                splice: Some(SubgraphSplice::NodeInput {
                    node: exp,
                    input_index: 0,
                    new_index: 0,
                }),
            },
            IssueCode::BadGraph,
        ),
        (
            Edit::InsertSubgraph {
                nodes: vec![SubgraphNode {
                    op: "test.unknown".into(),
                    v: 1,
                    params: json!({}),
                    inputs: vec![SubgraphPort::Input { id: InputId(0) }],
                    seed: None,
                    enabled: true,
                }],
                splice: None,
            },
            IssueCode::UnknownOp,
        ),
        (
            Edit::InsertSubgraph {
                nodes: vec![SubgraphNode {
                    op: "image.blank".into(),
                    v: 1,
                    params: json!({ "width": 8, "height": 8, "format": "rgba8" }),
                    inputs: Vec::new(),
                    seed: None,
                    enabled: false,
                }],
                splice: None,
            },
            IssueCode::BadInput,
        ),
        // RemoveSubgraph：参照中ノードを replacement なし・自分自身・子孫へ差し替え
        (
            Edit::RemoveSubgraph {
                node: blend,
                replacement: None,
            },
            IssueCode::BadGraph,
        ),
        (
            Edit::RemoveSubgraph {
                node: exp,
                replacement: Some(PortRef::Node { id: exp }),
            },
            IssueCode::BadGraph,
        ),
        (
            Edit::RemoveSubgraph {
                node: exp,
                replacement: Some(PortRef::Node { id: blend }),
            },
            IssueCode::BadGraph,
        ),
        // AddInput：Primary 追加拒否
        (
            Edit::AddInput {
                role: InputRole::Primary,
                decode: DecodeOptions::default(),
                reuse_existing: false,
                promote_working_color_space: None,
            },
            IssueCode::BadGraph,
        ),
    ];

    for (edit, want_code) in bad_cases {
        let err = sess
            .commit(&engine, edit.clone(), CommitMode::Step)
            .unwrap_err();
        assert_eq!(invalid_code(&err), Some(want_code), "{edit:?}");
        assert_eq!(
            (
                sess.head().to_canonical_json().unwrap(),
                sess.current().to_canonical_json().unwrap(),
                sess.rev(),
                sess.history_len(),
            ),
            saved_state,
            "拒否された編集操作 {edit:?} でセッション状態が 1 ビットも変わらないこと"
        );
    }

    // preview_if + compile_snapshot で型不一致（RGB8 を layer.blend の mask ポート 2 へ接続）を拒否
    let type_err = sess.preview_if(
        &engine,
        Edit::RewireNode {
            node: blend,
            inputs: vec![
                PortRef::Node { id: exp },
                PortRef::Node { id: blank },
                PortRef::Node { id: exp },
            ],
        },
        |snap| {
            engine
                .compile_snapshot(snap, &shapes, None)
                .map_err(EngineError::Invalid)
        },
    );
    assert_eq!(
        invalid_code(&type_err.err().unwrap()),
        Some(IssueCode::BadInput)
    );
    assert_eq!(
        (
            sess.head().to_canonical_json().unwrap(),
            sess.current().to_canonical_json().unwrap(),
            sess.rev(),
            sess.history_len(),
        ),
        saved_state
    );

    // 無効化したノードを RewireNode で 0 入力化すると BadInput で拒否
    sess.commit(
        &engine,
        Edit::SetEnabled {
            node: exp,
            enabled: false,
        },
        CommitMode::Step,
    )
    .unwrap();
    let err_empty = sess
        .commit(
            &engine,
            Edit::RewireNode {
                node: exp,
                inputs: Vec::new(),
            },
            CommitMode::Step,
        )
        .unwrap_err();
    assert_eq!(invalid_code(&err_empty), Some(IssueCode::BadInput));

    // 0 入力の `image.blank` がメインチェーンのルートにある文書（M22 段 3 レイヤー展開文書）：
    // `image.blank` 自体（NodeId(1)）の RemoveNode / MoveNode は引き続き BadGraph で保護され、
    // AddNode はキャンバス起点直後へ安全に挿入できる。非 `image.blank` の 0 入力根は 3 操作すべて BadGraph。
    let mut g_blank = Graph::new_single();
    g_blank.nodes.push(kura_engine::Node {
        id: NodeId(1),
        op: "image.blank".into(),
        v: 1,
        params: json!({ "width": 16, "height": 16, "format": "rgba8" }),
        inputs: Vec::new(),
        seed: 1,
        enabled: true,
        meta: None,
    });
    g_blank.outputs[0].from = PortRef::Node { id: NodeId(1) };
    g_blank.next_id = 2;
    let mut s_blank =
        EditSession::open(&engine, &g_blank, Digest([1; 32]), HistoryLimits::default()).unwrap();
    for e in [
        Edit::RemoveNode { node: NodeId(1) },
        Edit::MoveNode {
            node: NodeId(1),
            to: 0,
        },
    ] {
        let err = s_blank
            .commit(&engine, e.clone(), CommitMode::Step)
            .unwrap_err();
        assert_eq!(invalid_code(&err), Some(IssueCode::BadGraph), "{e:?}");
    }
    let added = s_blank
        .commit(
            &engine,
            Edit::AddNode {
                at: 0,
                op: "image.flip".into(),
                v: 1,
                params: json!({}),
                seed: None,
                extra_inputs: Vec::new(),
            },
            CommitMode::Step,
        )
        .unwrap();
    assert_eq!(added.created, Some(NodeId(2)));
    assert_eq!(s_blank.head().backbone_chain().unwrap(), vec![NodeId(2)]);
    assert_eq!(
        s_blank
            .head()
            .nodes()
            .find(|n| n.id == NodeId(2))
            .unwrap()
            .inputs,
        [PortRef::Node { id: NodeId(1) }]
    );

    let mut g_unknown_root = g_blank.clone();
    g_unknown_root.nodes[0].op = "image.flip".into();
    g_unknown_root.nodes[0].params = json!({ "axis": "horizontal" });
    let mut s_unknown = EditSession::open(
        &engine,
        &g_unknown_root,
        Digest([1; 32]),
        HistoryLimits::default(),
    )
    .unwrap();
    for e in [
        Edit::AddNode {
            at: 0,
            op: "image.flip".into(),
            v: 1,
            params: json!({}),
            seed: None,
            extra_inputs: Vec::new(),
        },
        Edit::RemoveNode { node: NodeId(1) },
        Edit::MoveNode {
            node: NodeId(1),
            to: 0,
        },
    ] {
        let err = s_unknown
            .commit(&engine, e.clone(), CommitMode::Step)
            .unwrap_err();
        assert_eq!(invalid_code(&err), Some(IssueCode::BadGraph), "{e:?}");
    }

    // MAX_USER_NODE_ID 超過と max_nodes 超過
    let mut g_hi = Graph::new_single();
    g_hi.next_id = MAX_USER_NODE_ID - 1;
    let mut s_hi =
        EditSession::open(&engine, &g_hi, Digest([1; 32]), HistoryLimits::default()).unwrap();
    let err_id = s_hi
        .commit(
            &engine,
            Edit::InsertSubgraph {
                nodes: vec![
                    SubgraphNode {
                        op: "image.blank".into(),
                        v: 1,
                        params: json!({ "width": 8, "height": 8, "format": "rgba8" }),
                        inputs: Vec::new(),
                        seed: None,
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "image.flip".into(),
                        v: 1,
                        params: json!({}),
                        inputs: vec![SubgraphPort::New { index: 0 }],
                        seed: None,
                        enabled: true,
                    },
                ],
                splice: None,
            },
            CommitMode::Step,
        )
        .unwrap_err();
    assert_eq!(invalid_code(&err_id), Some(IssueCode::TooLarge));

    let tiny_engine = Engine::with_limits(Limits {
        max_nodes: 2,
        ..Limits::default()
    })
    .unwrap();
    let mut s_tiny = EditSession::open(
        &tiny_engine,
        &Graph::new_single(),
        Digest([1; 32]),
        HistoryLimits::default(),
    )
    .unwrap();
    let err_lim = s_tiny
        .commit(
            &tiny_engine,
            Edit::InsertSubgraph {
                nodes: vec![
                    SubgraphNode {
                        op: "image.blank".into(),
                        v: 1,
                        params: json!({ "width": 8, "height": 8, "format": "rgba8" }),
                        inputs: Vec::new(),
                        seed: None,
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "image.flip".into(),
                        v: 1,
                        params: json!({}),
                        inputs: vec![SubgraphPort::New { index: 0 }],
                        seed: None,
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "image.flip".into(),
                        v: 1,
                        params: json!({}),
                        inputs: vec![SubgraphPort::New { index: 1 }],
                        seed: None,
                        enabled: true,
                    },
                ],
                splice: None,
            },
            CommitMode::Step,
        )
        .unwrap_err();
    assert_eq!(invalid_code(&err_lim), Some(IssueCode::TooLarge));
}

/// E67-5：ブランチ上の巨大な `paint.actions`（複数 `AppendLog` チャンク）が、他枝の追加・移動・削除・入力管理を
/// 繰り返しても `Snapshot::shares_node`（`Arc<SNode>`）と `Plan::shares_node`（`Arc<PlannedNode>`）の
/// 両方で共有され続け、`NodeCache` ヒットも保たれること。
#[test]
fn e67_arc_sharing_and_incremental_plan_reuse_across_branch_edits() {
    let engine = engine();
    let bg = make_image(64, 48, PixelFormat::Rgba8, 55);
    let shapes = BTreeMap::from([(InputId(0), bg.shape())]);
    let fin_in = BTreeMap::from([(
        InputId(0),
        FingerprintedInput::new(bg.clone(), Digest([5; 32])).unwrap(),
    )]);

    let mut sess = EditSession::open(
        &engine,
        &Graph::new_single(),
        Digest([5; 32]),
        HistoryLimits::default(),
    )
    .unwrap();

    // 200 ストローク（AppendLog 4 チャンク超）を持つレイヤー 1 を挿入
    let strokes: Vec<PaintAction> = (0..200i64)
        .map(|i| {
            let x = (i * 7) % 56;
            let y = (i * 5) % 40;
            stroke(
                &[(x, y), (x + 4, y + 3)],
                2,
                [200, (i % 250) as u8, 50, 255],
            )
        })
        .collect();
    let blend1 = sess
        .commit(
            &engine,
            Edit::InsertSubgraph {
                nodes: vec![
                    SubgraphNode {
                        op: "image.blank".into(),
                        v: 1,
                        params: json!({ "width": 64, "height": 48, "format": "rgba8" }),
                        inputs: Vec::new(),
                        seed: Some(1),
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "paint.actions".into(),
                        v: 1,
                        params: json!({ "actions": strokes }),
                        inputs: vec![SubgraphPort::New { index: 0 }],
                        seed: Some(2),
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "layer.blend".into(),
                        v: 1,
                        params: json!({ "mode": "normal", "opacity": 0.9 }),
                        inputs: vec![
                            SubgraphPort::Input { id: InputId(0) },
                            SubgraphPort::New { index: 1 },
                        ],
                        seed: Some(3),
                        enabled: true,
                    },
                ],
                splice: Some(SubgraphSplice::Output {
                    output: OutputId(0),
                    new_index: 2,
                }),
            },
            CommitMode::Step,
        )
        .unwrap()
        .created
        .unwrap();
    let huge_paint = NodeId(blend1.0 - 1);

    let snap0 = sess.head().clone();
    let plan0 = engine.compile_snapshot(&snap0, &shapes, None).unwrap();
    let mut cache = NodeCache::new(32 << 20);
    engine
        .render_cached(
            &plan0,
            &fin_in,
            &mut cache,
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap();
    let fps0 = engine.fingerprints(&plan0, &fin_in).unwrap();
    let paint_fp = fps0.nodes[&huge_paint];
    assert!(cache.contains(&paint_fp));

    // レイヤー 2 追加 → メインチェーンフィルタ追加 → 入力スロット追加/掃除 → レイヤー 2 削除
    let blend2 = sess
        .commit(
            &engine,
            Edit::InsertSubgraph {
                nodes: vec![
                    SubgraphNode {
                        op: "image.blank".into(),
                        v: 1,
                        params: json!({ "width": 64, "height": 48, "format": "rgba8", "color": [0, 80, 200, 120] }),
                        inputs: Vec::new(),
                        seed: Some(4),
                        enabled: true,
                    },
                    SubgraphNode {
                        op: "layer.blend".into(),
                        v: 1,
                        params: json!({ "mode": "normal", "opacity": 0.6 }),
                        inputs: vec![
                            SubgraphPort::Node { id: blend1 },
                            SubgraphPort::New { index: 0 },
                        ],
                        seed: Some(5),
                        enabled: true,
                    },
                ],
                splice: Some(SubgraphSplice::Output {
                    output: OutputId(0),
                    new_index: 1,
                }),
            },
            CommitMode::Step,
        )
        .unwrap()
        .created
        .unwrap();
    let plan1 = engine
        .compile_snapshot(sess.head(), &shapes, Some(&plan0))
        .unwrap();
    assert!(sess.head().shares_node(&snap0, huge_paint));
    assert!(plan1.shares_node(&plan0, huge_paint));

    // メインチェーンへフィルタ追加（blend1 と blend2 の間）
    sess.commit(
        &engine,
        Edit::AddNode {
            at: 1,
            op: "adjust.exposure".into(),
            v: 1,
            params: json!({ "ev": 0.25 }),
            seed: Some(6),
            extra_inputs: Vec::new(),
        },
        CommitMode::Step,
    )
    .unwrap();
    let plan2 = engine
        .compile_snapshot(sess.head(), &shapes, Some(&plan1))
        .unwrap();
    assert!(sess.head().shares_node(&snap0, huge_paint));
    assert!(plan2.shares_node(&plan0, huge_paint));

    // レイヤー 2 を RemoveSubgraph で削除してもレイヤー 1 の huge_paint は Arc 共有＋キャッシュヒット！
    let prev_node = sess.head().node(blend2).unwrap().inputs[0];
    sess.commit(
        &engine,
        Edit::RemoveSubgraph {
            node: blend2,
            replacement: Some(prev_node),
        },
        CommitMode::Step,
    )
    .unwrap();
    let plan3 = engine
        .compile_snapshot(sess.head(), &shapes, Some(&plan2))
        .unwrap();
    assert!(sess.head().shares_node(&snap0, huge_paint));
    assert!(plan3.shares_node(&plan0, huge_paint));

    let r3 = engine
        .render_cached(
            &plan3,
            &fin_in,
            &mut cache,
            &RenderOptions::default(),
            &NoMonitor,
        )
        .unwrap();
    assert!(
        r3.stats.hits >= 1 && cache.contains(&paint_fp),
        "他枝の追加・削除後も huge_paint がキャッシュヒットを維持する"
    );
}
