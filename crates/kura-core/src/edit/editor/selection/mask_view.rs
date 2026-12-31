//! 確定済みマスクブランチの読み戻し（`［選択範囲に戻す］`）・下流恒等性検証・マスクプレビュー配信。

use std::collections::BTreeMap;
use std::time::Instant;

use kura_engine::doc::{
    DecodeOptions, Graph, InputId, InputRole, InputSlot, LayerChannel, Node, NodeId, OutputId,
    PortRef,
};
use kura_engine::geom::IPoint;
use kura_engine::imaging::warp::{OutsideFill, TransformCanvas};
use kura_engine::mapping::SpaceMap;
use kura_engine::ops::image::transform::TransformParams;
use kura_engine::ops::image::warp::WarpParams;
use kura_engine::ops::mask::MaskFormat;
use kura_engine::ops::mask::color_range::ColorRangeParams;
use kura_engine::ops::mask::combine::CombineParams;
use kura_engine::ops::mask::paint::{MaskPaintAction, MaskPaintParams};
use kura_engine::ops::mask::refine::RefineParams;
use kura_engine::ops::mask::shape::{ShapeKind, ShapeParams};
use kura_engine::ops::mask::wand::WandParams;
use kura_engine::render::area::AreaRequest;
use kura_engine::render::estimate::{EstimateSpec, Source};
use kura_engine::render::region::{Area, VIEW_TILE};
use kura_engine::value::PixelFormat;
use kura_engine::{EngineError, Monitor, Shape};

use super::super::histogram::{SeamLastGuard, compile_port_plan, plan_inputs};
use super::super::view::{ImageViewport, shape_size, view_level};
use super::super::{EditorEnv, EditorError, Problem, ProblemCode, State, editor_of, settle};
use super::eval::scan_mask_tiles;
use super::expr::{
    MAX_SELECTION_DEPTH, MAX_SELECTION_NODES, MaskViewInfo, MaskViewOutcome, SelectionExpr,
};
use super::state::PublishedMask;
use crate::library::hex;

// ===== 確定済みマスクブランチの読み戻し（段 6：`［選択範囲に戻す］`）＆プレビュー配信 =====

/// 合流ノード（`layer.blend` / `mask.fill` / `mask.erase`）のマスク入力ポート添字と参照を返す。
pub(super) fn node_mask_port(node: &Node) -> Option<(usize, PortRef)> {
    match node.op.as_str() {
        "layer.blend" => node.inputs.get(2).copied().map(|p| (2, p)),
        "mask.fill" | "mask.erase" => node.inputs.get(1).copied().map(|p| (1, p)),
        _ => None,
    }
}

/// 指定ノードが出力 0 のメインチェーン上（またはレイヤー階層内）にあり、下流（および祖先分離グループ）に座標系・種類を変える
/// 有効操作がないこと（出力 0 座標系と一致すること）を検証する。
pub(in crate::edit::editor) fn ensure_downstream_identity(
    plan: &kura_engine::render::Plan,
    output: OutputId,
    node_id: NodeId,
    no_chain_msg: &str,
    non_identity_msg: &str,
) -> Result<(), EditorError> {
    ensure_downstream_identity_slice(plan, output, node_id, false, no_chain_msg, non_identity_msg)
}

/// 指定ノード自身を含めて出力 0 までの下流に座標系・種類を変える有効操作がないことを検証する（挿入位置チェック用）。
pub(in crate::edit::editor) fn ensure_downstream_identity_including(
    plan: &kura_engine::render::Plan,
    output: OutputId,
    node_id: NodeId,
    no_chain_msg: &str,
    non_identity_msg: &str,
) -> Result<(), EditorError> {
    ensure_downstream_identity_slice(plan, output, node_id, true, no_chain_msg, non_identity_msg)
}

fn ensure_downstream_identity_slice(
    plan: &kura_engine::render::Plan,
    output: OutputId,
    node_id: NodeId,
    include_self: bool,
    no_chain_msg: &str,
    non_identity_msg: &str,
) -> Result<(), EditorError> {
    let links = plan
        .spine_space_chain(output)
        .ok_or_else(|| EditorError::Invalid {
            message: no_chain_msg.into(),
            issues: Vec::new(),
        })?;
    let pos = links
        .iter()
        .position(|l| l.node == node_id)
        .ok_or_else(|| EditorError::Invalid {
            message: format!("ノード {} は出力につながっていません", node_id.0),
            issues: Vec::new(),
        })?;
    let start = if include_self { pos } else { pos + 1 };
    for link in &links[start..] {
        if !link.enabled {
            continue;
        }
        if link.space != SpaceMap::Identity
            || link.input.kind() != link.output.kind()
            || link.op == "image.trim_alpha"
        {
            return Err(EditorError::Invalid {
                message: non_identity_msg.into(),
                issues: Vec::new(),
            });
        }
    }
    Ok(())
}

/// グループ・クリッピング階層内のノードも含め、マスク／描画が出力 0 座標系と一致することを検証する（M22 段 2）。
pub(in crate::edit::editor) fn ensure_downstream_identity_for_layer(
    plan: &kura_engine::render::Plan,
    graph: &Graph,
    output: OutputId,
    node_id: NodeId,
    no_chain_msg: &str,
    non_identity_msg: &str,
) -> Result<(), EditorError> {
    let links = plan
        .spine_space_chain(output)
        .ok_or_else(|| EditorError::Invalid {
            message: no_chain_msg.into(),
            issues: Vec::new(),
        })?;
    if links.iter().any(|l| l.node == node_id) {
        return ensure_downstream_identity(plan, output, node_id, no_chain_msg, non_identity_msg);
    }
    // メインチェーン外（グループ子／クリップ子）の場合：レイヤー階層を遡って祖先分離グループの幾何変換を検証し、
    // 最上位 Root 祖先から出力 0 までの下流恒等性を確認する。
    // 重要：`IsolatedGroup` `G` が `ClippedBase` となっている場合、`ChainTarget::Clip(G)` のクリップ子は
    // `G` の外側（親の座標系）で合成されるため、`cur_chain == ChainTarget::Group(pid)` のときだけ `pl` の
    // `offset`/`resize_node` を検査する。
    let parsed = super::super::layers::tree::parse_graph(graph, output).ok_or_else(|| {
        EditorError::Invalid {
            message: format!("ノード {} は出力につながっていません", node_id.0),
            issues: Vec::new(),
        }
    })?;
    let layer = parsed.layer(node_id).ok_or_else(|| EditorError::Invalid {
        message: format!("ノード {} は出力につながっていません", node_id.0),
        issues: Vec::new(),
    })?;
    let mut cur_chain = layer.chain;
    let mut cur_parent = layer.parent;
    let mut hops = 0usize;
    while let Some(pid) = cur_parent {
        hops += 1;
        if hops > parsed.layers.len() + 1 {
            break;
        }
        let Some(pl) = parsed.layer(pid) else {
            break;
        };
        if pl.kind == super::super::layers::LayerKind::IsolatedGroup
            && matches!(cur_chain, super::super::layers::ChainTarget::Group(gid) if gid == pid)
            && (pl.body_offset().is_ok_and(|o| o != IPoint { x: 0, y: 0 })
                || pl.has_branch_transform())
        {
            return Err(EditorError::Invalid {
                message: non_identity_msg.into(),
                issues: Vec::new(),
            });
        }
        cur_chain = pl.chain;
        cur_parent = pl.parent;
    }
    let root_ancestor = parsed.root_ancestor(node_id).unwrap_or(node_id);
    ensure_downstream_identity(plan, output, root_ancestor, no_chain_msg, non_identity_msg)
}

/// 指定した確定済みマスク付き操作ノードから、そのマスクブランチを [`SelectionExpr`] へ逆変換する。
/// 下流に `SpaceMap::Identity` でない操作（`crop`/`resize`/`rotate` 等）がある場合は座標系が合わないため拒否する。
pub(super) fn extract_selection_from_node(
    st: &State,
    node_id: NodeId,
) -> Result<SelectionExpr, EditorError> {
    let g = st.session.current().to_graph();
    ensure_downstream_identity_for_layer(
        &st.plan,
        &g,
        st.output,
        node_id,
        "この文書から選択範囲を読み戻せません",
        "後ろに大きさや向きを変える操作があるため、選択範囲に戻せません",
    )?;
    let by_id: BTreeMap<NodeId, &Node> = g.nodes.iter().map(|n| (n.id, n)).collect();
    let target = by_id
        .get(&node_id)
        .copied()
        .ok_or_else(|| EditorError::Invalid {
            message: format!("ノード {} が見つかりません", node_id.0),
            issues: Vec::new(),
        })?;
    let base_port = *target.inputs.first().ok_or_else(|| EditorError::Invalid {
        message: format!("ノード {} にベース入力がありません", node_id.0),
        issues: Vec::new(),
    })?;
    let (_, mask_port) = node_mask_port(target).ok_or_else(|| EditorError::Invalid {
        message: format!("ノード {} にはマスクがありません", node_id.0),
        issues: Vec::new(),
    })?;
    let shapes = st.shapes_for(st.session.current());
    let mut visited = 0usize;
    let expr = parse_mask_expr(
        &g.inputs,
        &shapes,
        &by_id,
        base_port,
        mask_port,
        0,
        &mut visited,
    )?;
    // 適用時に常設した恒等 `mask.refine(0, 0, false)` が末尾にあれば素の形へ戻す
    let normalized = match expr {
        SelectionExpr::Refine {
            base,
            morph: 0,
            feather,
            invert: false,
        } if feather <= 0.0 => *base,
        other => other,
    };
    Ok(normalized)
}

fn parse_mask_expr(
    graph_inputs: &[InputSlot],
    shapes: &BTreeMap<InputId, Shape>,
    by_id: &BTreeMap<NodeId, &Node>,
    base_port: PortRef,
    port: PortRef,
    depth: usize,
    visited: &mut usize,
) -> Result<SelectionExpr, EditorError> {
    if depth >= MAX_SELECTION_DEPTH || *visited >= MAX_SELECTION_NODES {
        return Err(EditorError::Invalid {
            message: "マスクブランチが複雑すぎるため選択範囲に戻せません".into(),
            issues: Vec::new(),
        });
    }
    let id = match port {
        PortRef::Node { id } => id,
        PortRef::Input { id } => {
            if let Some(slot) = graph_inputs.iter().find(|s| s.id == id) {
                if slot.role == InputRole::Primary
                    && slot
                        .decode
                        .layer
                        .is_some_and(|l| l.channel == LayerChannel::Mask)
                {
                    return Ok(SelectionExpr::PrimaryMask {
                        decode: slot.decode.clone(),
                    });
                }
                if let InputRole::Fixed { hash } = slot.role
                    && slot.decode == DecodeOptions::default()
                    && matches!(
                        shapes.get(&id),
                        Some(Shape::Image {
                            fmt: PixelFormat::Gray8 | PixelFormat::Gray16,
                            ..
                        })
                    )
                {
                    return Ok(SelectionExpr::FixedMask { hash });
                }
            }
            return Err(EditorError::Invalid {
                message: "固定素材などの外部マスクは選択範囲に戻せません".into(),
                issues: Vec::new(),
            });
        }
    };
    let n = by_id
        .get(&id)
        .copied()
        .ok_or_else(|| EditorError::Invalid {
            message: format!("マスクノード {} が見つかりません", id.0),
            issues: Vec::new(),
        })?;
    *visited += 1;
    if !n.enabled {
        // 無効化された中間の `mask.refine`/`mask.paint`/`mask.combine`/`image.transform`/`image.warp` は入力 0 を透過する
        if matches!(
            n.op.as_str(),
            "mask.refine" | "mask.paint" | "mask.combine" | "image.transform" | "image.warp"
        ) && let Some(&in0) = n.inputs.first()
        {
            return parse_mask_expr(
                graph_inputs,
                shapes,
                by_id,
                base_port,
                in0,
                depth + 1,
                visited,
            );
        }
        return Err(EditorError::Invalid {
            message: format!("無効化されたマスク起点（{}）は選択範囲に戻せません", n.op),
            issues: Vec::new(),
        });
    }
    match n.op.as_str() {
        "mask.shape" => {
            if n.inputs.first().copied() != Some(base_port) {
                return Err(EditorError::Invalid {
                    message: "別の基準ポートを参照するマスクは選択範囲に戻せません".into(),
                    issues: Vec::new(),
                });
            }
            let mut p: ShapeParams =
                serde_json::from_value(n.params.clone()).map_err(|e| EditorError::Invalid {
                    message: format!("mask.shape の引数を読めません：{e}"),
                    issues: Vec::new(),
                })?;
            p.format = MaskFormat::Gray8;
            Ok(SelectionExpr::Shape(p))
        }
        "mask.wand" => {
            if n.inputs.first().copied() != Some(base_port) {
                return Err(EditorError::Invalid {
                    message: "別の基準ポートを参照する自動選択マスクは選択範囲に戻せません".into(),
                    issues: Vec::new(),
                });
            }
            let mut p: WandParams =
                serde_json::from_value(n.params.clone()).map_err(|e| EditorError::Invalid {
                    message: format!("mask.wand の引数を読めません：{e}"),
                    issues: Vec::new(),
                })?;
            p.format = MaskFormat::Gray8;
            Ok(SelectionExpr::Wand(p))
        }
        "mask.color_range" => {
            if n.inputs.first().copied() != Some(base_port) {
                return Err(EditorError::Invalid {
                    message: "別の基準ポートを参照する色域マスクは選択範囲に戻せません".into(),
                    issues: Vec::new(),
                });
            }
            let mut p: ColorRangeParams =
                serde_json::from_value(n.params.clone()).map_err(|e| EditorError::Invalid {
                    message: format!("mask.color_range の引数を読めません：{e}"),
                    issues: Vec::new(),
                })?;
            p.format = MaskFormat::Gray8;
            Ok(SelectionExpr::ColorRange(p))
        }
        "mask.paint" => {
            let in0 = *n.inputs.first().ok_or_else(|| EditorError::Invalid {
                message: "mask.paint の入力がありません".into(),
                issues: Vec::new(),
            })?;
            let p: MaskPaintParams =
                serde_json::from_value(n.params.clone()).map_err(|e| EditorError::Invalid {
                    message: format!("mask.paint の引数を読めません：{e}"),
                    issues: Vec::new(),
                })?;
            let actions: Vec<MaskPaintAction> = p.actions.iter().cloned().collect();
            let base = if is_empty_mask_shape(by_id, base_port, in0) {
                None
            } else {
                Some(Box::new(parse_mask_expr(
                    graph_inputs,
                    shapes,
                    by_id,
                    base_port,
                    in0,
                    depth + 1,
                    visited,
                )?))
            };
            Ok(SelectionExpr::Paint { base, actions })
        }
        "mask.combine" => {
            let (Some(&a_port), Some(&b_port)) = (n.inputs.first(), n.inputs.get(1)) else {
                return Err(EditorError::Invalid {
                    message: "mask.combine の入力が足りません".into(),
                    issues: Vec::new(),
                });
            };
            let p: CombineParams =
                serde_json::from_value(n.params.clone()).map_err(|e| EditorError::Invalid {
                    message: format!("mask.combine の引数を読めません：{e}"),
                    issues: Vec::new(),
                })?;
            let a = parse_mask_expr(
                graph_inputs,
                shapes,
                by_id,
                base_port,
                a_port,
                depth + 1,
                visited,
            )?;
            let b = parse_mask_expr(
                graph_inputs,
                shapes,
                by_id,
                base_port,
                b_port,
                depth + 1,
                visited,
            )?;
            Ok(SelectionExpr::Combine {
                mode: p.mode,
                a: Box::new(a),
                b: Box::new(b),
            })
        }
        "mask.refine" => {
            let in0 = *n.inputs.first().ok_or_else(|| EditorError::Invalid {
                message: "mask.refine の入力がありません".into(),
                issues: Vec::new(),
            })?;
            let p: RefineParams =
                serde_json::from_value(n.params.clone()).map_err(|e| EditorError::Invalid {
                    message: format!("mask.refine の引数を読めません：{e}"),
                    issues: Vec::new(),
                })?;
            let base = parse_mask_expr(
                graph_inputs,
                shapes,
                by_id,
                base_port,
                in0,
                depth + 1,
                visited,
            )?;
            Ok(SelectionExpr::Refine {
                base: Box::new(base),
                morph: p.morph,
                feather: p.feather,
                invert: p.invert,
            })
        }
        "image.transform" => {
            let in0 = *n.inputs.first().ok_or_else(|| EditorError::Invalid {
                message: "image.transform の入力がありません".into(),
                issues: Vec::new(),
            })?;
            let mut p: TransformParams =
                serde_json::from_value(n.params.clone()).map_err(|e| EditorError::Invalid {
                    message: format!("image.transform の引数を読めません：{e}"),
                    issues: Vec::new(),
                })?;
            if p.canvas != TransformCanvas::Keep || p.outside != OutsideFill::Mask {
                return Err(EditorError::Invalid {
                    message: "canvas = keep・outside = mask 以外の image.transform を含むマスクは選択範囲に戻せません".into(),
                    issues: Vec::new(),
                });
            }
            p.preview_bounds = None;
            let base = parse_mask_expr(
                graph_inputs,
                shapes,
                by_id,
                base_port,
                in0,
                depth + 1,
                visited,
            )?;
            Ok(SelectionExpr::Transform {
                base: Box::new(base),
                params: p,
            })
        }
        "image.warp" => {
            let in0 = *n.inputs.first().ok_or_else(|| EditorError::Invalid {
                message: "image.warp の入力がありません".into(),
                issues: Vec::new(),
            })?;
            let mut p: WarpParams =
                serde_json::from_value(n.params.clone()).map_err(|e| EditorError::Invalid {
                    message: format!("image.warp の引数を読めません：{e}"),
                    issues: Vec::new(),
                })?;
            if p.canvas != TransformCanvas::Keep || p.outside != OutsideFill::Mask {
                return Err(EditorError::Invalid {
                    message: "canvas = keep・outside = mask 以外の image.warp を含むマスクは選択範囲に戻せません".into(),
                    issues: Vec::new(),
                });
            }
            p.preview_bounds = None;
            p.preview_level = 0;
            let base = parse_mask_expr(
                graph_inputs,
                shapes,
                by_id,
                base_port,
                in0,
                depth + 1,
                visited,
            )?;
            Ok(SelectionExpr::Warp {
                base: Box::new(base),
                params: p,
            })
        }
        other => Err(EditorError::Invalid {
            message: format!("操作 {other} を含むマスクは選択範囲に戻せません"),
            issues: Vec::new(),
        }),
    }
}

fn is_empty_mask_shape(by_id: &BTreeMap<NodeId, &Node>, base_port: PortRef, port: PortRef) -> bool {
    let PortRef::Node { id } = port else {
        return false;
    };
    let Some(n) = by_id.get(&id).copied() else {
        return false;
    };
    if !n.enabled || n.op != "mask.shape" || n.inputs.first().copied() != Some(base_port) {
        return false;
    }
    serde_json::from_value::<ShapeParams>(n.params.clone())
        .is_ok_and(|p| p.kind == ShapeKind::Empty)
}

/// 確定済みマスク付き操作（`layer.blend` / `mask.fill` / `mask.erase`）のマスクブランチを評価して公開する（`edit_mask_view` の本体）。
/// 段 6 の右パネル `24×18px` サムネイルおよび `［ブラシで修正］` オーバーレイ表示のタイルを `/edit/{session}/mask/{key}/{level}/{tx}/{ty}` で配る。
pub fn mask_view(
    env: &EditorEnv<'_>,
    session: &str,
    node: NodeId,
    vp: &ImageViewport,
) -> Result<MaskViewOutcome, EditorError> {
    let editor = editor_of(env, session)?;
    let ticket = editor.mask_latest.issue(editor.cancel.clone());
    // 複数サムネイルの並列要求を潰さないよう、mask_view では最新世代で他を間引かず cancel のみ監視する
    let mut guard = editor.lock_state();
    let st = guard.as_mut().ok_or(EditorError::NoSession)?;
    if ticket.canceled() {
        return Err(EditorError::Canceled);
    }
    if st.plan_rev != st.session.rev() {
        return Ok(MaskViewOutcome::Failed(Problem {
            code: ProblemCode::Invalid,
            message: "今の文書の計画を作れません".into(),
            issues: Vec::new(),
        }));
    }
    let started = Instant::now();
    let snap = st.session.current().clone();
    let Some(mask_port) = snap
        .nodes()
        .find(|n| n.id == node)
        .and_then(|n| match n.op {
            "layer.blend" => n.inputs.get(2).copied(),
            "mask.fill" | "mask.erase" => n.inputs.get(1).copied(),
            _ => None,
        })
    else {
        return Ok(MaskViewOutcome::Failed(Problem {
            code: ProblemCode::Invalid,
            message: format!("ノード {} にはマスクがありません", node.0),
            issues: Vec::new(),
        }));
    };

    let mask_plan = match compile_port_plan(&editor, st, &snap, mask_port) {
        Ok(p) => p,
        Err(e) => {
            return Ok(MaskViewOutcome::Failed(
                EditorError::from_engine("マスクの計画を作れません", e).problem(),
            ));
        }
    };
    let Some(mask_full_shape) = mask_plan
        .output_shapes()
        .into_iter()
        .find(|(id, _)| *id == st.output)
        .map(|(_, s)| s)
    else {
        return Ok(MaskViewOutcome::Failed(Problem {
            code: ProblemCode::Invalid,
            message: "マスクの出力がありません".into(),
            issues: Vec::new(),
        }));
    };
    if !matches!(mask_full_shape, Shape::Image { .. }) {
        return Ok(MaskViewOutcome::Failed(Problem {
            code: ProblemCode::Invalid,
            message: "マスクは 1 枚の画像である必要があります".into(),
            issues: Vec::new(),
        }));
    }
    let want = view_level(&mask_full_shape, vp.scale, vp.interacting, st.pixel_art);
    let lp = match editor.runtime.preview(|e| e.plan_level(&mask_plan, want)) {
        Ok(lp) => lp,
        Err(e) => {
            return Ok(MaskViewOutcome::Failed(
                EditorError::from_engine("マスクのレベルの計画を作れません", e).problem(),
            ));
        }
    };
    let level = lp.plan.level();
    let lp_inputs = plan_inputs(&lp.plan, &st.inputs);
    let fps = match editor
        .runtime
        .preview(|e| e.fingerprints(&lp.plan, &lp_inputs))
    {
        Ok(fps) => fps,
        Err(e) => {
            return Ok(MaskViewOutcome::Failed(
                EditorError::from_engine("マスクの指紋を求められません", e).problem(),
            ));
        }
    };
    let Some(out_fp) = fps
        .outputs
        .iter()
        .find(|(id, _)| *id == st.output)
        .map(|(_, fp)| *fp)
    else {
        return Ok(MaskViewOutcome::Failed(Problem {
            code: ProblemCode::Failed,
            message: "マスクの出力指紋がありません".into(),
            issues: Vec::new(),
        }));
    };
    let key = hex(&out_fp.0.0[..8]);
    let full = shape_size(&mask_full_shape);

    // 同じ (key, level) が既に公開キャッシュにあれば再描画せず即返す
    if let Some(cached) = editor.published_mask_value(&key, level) {
        let canvas = shape_size(&cached.shape());
        let (tiles, _) = scan_mask_tiles(&cached, full, level, true);
        return Ok(MaskViewOutcome::Shown(Box::new(MaskViewInfo {
            key,
            rev: st.session.rev().0,
            node,
            level,
            full,
            canvas,
            tile: VIEW_TILE,
            empty: tiles.is_empty(),
            tiles,
            ms: started.elapsed().as_secs_f64() * 1000.0,
        })));
    }

    let spec = EstimateSpec::new(0).all_inputs(&lp.plan, Source::Held);
    if let Err(e) = editor.runtime.admit_preview(
        &lp.plan,
        spec.clone(),
        &lp_inputs,
        &mut st.cache,
        &mut st.lease,
    ) {
        let problem = editor.admit_problem(&lp.plan, spec, st, e);
        settle(st);
        return Ok(MaskViewOutcome::Failed(problem));
    }
    let req = AreaRequest {
        output: st.output,
        area: Area::All,
    };
    let seams = lp.plan.seam_node_ids();
    let rendered = {
        let guard = SeamLastGuard::new(&mut st.cache, &seams);
        editor
            .runtime
            .preview(|e| e.render_area(&lp.plan, &lp_inputs, guard.cache, &req, None, &ticket))
    };
    settle(st);
    match rendered {
        Ok(ar) => {
            let canvas = shape_size(&ar.value.shape());
            let (tiles, _) = scan_mask_tiles(&ar.value, full, level, true);
            let bytes = ar.value.resident_bytes();
            editor.publish_mask(
                st,
                PublishedMask {
                    key: key.clone(),
                    node,
                    level,
                    bytes,
                    value: ar.value,
                },
            );
            Ok(MaskViewOutcome::Shown(Box::new(MaskViewInfo {
                key,
                rev: st.session.rev().0,
                node,
                level,
                full,
                canvas,
                tile: VIEW_TILE,
                empty: tiles.is_empty(),
                tiles,
                ms: started.elapsed().as_secs_f64() * 1000.0,
            })))
        }
        Err(e) if matches!(e.root(), EngineError::Canceled) => Err(EditorError::Canceled),
        Err(e) => Ok(MaskViewOutcome::Failed(
            EditorError::from_engine("マスクを描けません", e).problem(),
        )),
    }
}
