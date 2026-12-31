//! 描画・修正ルーティング（平坦文書・背景 `root_paint_node`・画素／画像レイヤー・ストリーミング）。

use kura_engine::EngineError;
use kura_engine::doc::{Graph, NodeId, PortRef};
use kura_engine::geom::coord_ok;
use kura_engine::paint::PaintAction;
use kura_engine::session::{CommitMode, Edit, SubgraphNode, SubgraphSplice};
use serde_json::{Value as Json, json};

use super::super::tree::{ParsedTree, extract_unit, parse_graph, prune_unreachable};
use super::super::{ChainTarget, LayerKind, PaintTarget};
use super::graph::{invalid, push_node, rewire_entry_ports, rewire_exit};
use crate::edit::editor::selection;
use crate::edit::editor::{
    ActivePaintStream, Editor, EditorError, State, StreamKind, commit_doc_checked, paint_edit,
    preview_checked, preview_continue_checked,
};

// ===== 4. 描画・修正ルーティング（平坦文書・背景 root_paint_node・画素／画像レイヤー・ストリーミング） =====

/// 描画・修正の実行モード（単発 1 操作確定 vs `EditSession::preview_continue_if` ストリーミング仮追記）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::edit::editor) enum PaintExecMode {
    /// 確定したヘッドへ適用し 1 回の Undo として即確定する（`Step::Paint`）。
    Commit,
    /// 現在の仮の値（なければ先頭）へ積み重ねて仮更新する（`Step::PaintStream`）。
    Stream,
}

/// 解決済みの描画実行経路（`Commit` 確定 / `StreamStart` `head()` から新規仮開始 / `StreamContinue` 同一ターゲット継続）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ResolvedPaintMode {
    Commit,
    StreamStart,
    StreamContinue,
}

impl ResolvedPaintMode {
    pub(super) fn uses_current(self) -> bool {
        matches!(self, Self::StreamContinue)
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_stream_edit(
    editor: &Editor,
    st: &mut State,
    kind: StreamKind,
    target: PaintTarget,
    edit: Edit,
    mode: ResolvedPaintMode,
    what: &str,
    explicit_created: Option<NodeId>,
) -> Result<Vec<NodeId>, EditorError> {
    match mode {
        ResolvedPaintMode::Commit => {
            let committed = editor
                .runtime
                .preview(|e| commit_doc_checked(e, st, edit, CommitMode::Step))
                .map_err(|e| EditorError::from_engine(what, e))?;
            if let Some(id) = committed.created {
                Ok(vec![id])
            } else if !committed.noop {
                Ok(explicit_created.into_iter().collect())
            } else {
                Ok(Vec::new())
            }
        }
        ResolvedPaintMode::StreamContinue => {
            let prev_created = st.paint_stream.and_then(|s| s.created);
            editor
                .runtime
                .preview(|e| preview_continue_checked(e, st, edit))
                .map_err(|e| EditorError::from_engine(what, e))?;
            st.paint_stream = st.session.is_provisional().then(|| ActivePaintStream {
                kind,
                rev: st.session.rev(),
                target,
                created: prev_created.or(explicit_created),
            });
            Ok(Vec::new())
        }
        ResolvedPaintMode::StreamStart => {
            // 無関係な未確定プレビューや別種／別ターゲットの仮ストリームは呑み込まず `head()` から新規開始する
            editor
                .runtime
                .preview(|e| preview_checked(e, st, edit))
                .map_err(|e| EditorError::from_engine(what, e))?;
            st.paint_stream = st.session.is_provisional().then(|| ActivePaintStream {
                kind,
                rev: st.session.rev(),
                target,
                created: explicit_created,
            });
            Ok(Vec::new())
        }
    }
}

/// `Step::Paint` / `Step::PaintStream` の統合描画・修正ルーティング（M22 段 2・M23 段 4）。
pub(in crate::edit::editor) fn paint_target(
    editor: &Editor,
    st: &mut State,
    target: PaintTarget,
    raw_actions: Vec<Json>,
    exec_mode: PaintExecMode,
) -> Result<Vec<NodeId>, EditorError> {
    if raw_actions.is_empty() {
        return Ok(Vec::new());
    }
    let mode = match exec_mode {
        PaintExecMode::Commit => ResolvedPaintMode::Commit,
        PaintExecMode::Stream if st.can_continue_stream(StreamKind::Paint, target) => {
            ResolvedPaintMode::StreamContinue
        }
        PaintExecMode::Stream => ResolvedPaintMode::StreamStart,
    };
    match target {
        PaintTarget::BackboneTail => {
            let base_snap = if mode.uses_current() {
                st.session.current().clone()
            } else {
                st.session.head().clone()
            };
            let edit = editor
                .runtime
                .preview(|e| paint_edit(e, &base_snap, raw_actions))
                .map_err(|e| EditorError::from_engine("編集操作を適用できません", e))?;
            apply_stream_edit(
                editor,
                st,
                StreamKind::Paint,
                target,
                edit,
                mode,
                "編集操作を適用できません",
                None,
            )
        }
        PaintTarget::Background => paint_on_background(editor, st, raw_actions, mode),
        PaintTarget::Layer(layer_id) => paint_on_layer(editor, st, layer_id, raw_actions, mode),
    }
}

/// 背景プリアンブル末尾（`parsed.root_chain_entry`）直後へ新ノード `new_id` を挿入し、
/// `Root.items[0]` の全 `entry_ports`（空なら `Root.exit_consumer`）を原子的に繋ぎ替える共通補助。
pub(in crate::edit::editor) fn splice_after_root_preamble(
    g: &mut Graph,
    parsed: &ParsedTree,
    new_id: NodeId,
) -> Result<(), EditorError> {
    let root_chain = parsed
        .chain(ChainTarget::Root)
        .ok_or_else(|| invalid("背景の接続先が見つかりません"))?
        .clone();
    let first_entry_ports = if let Some(&first_id) = root_chain.items.first() {
        let first_layer = parsed
            .layer(first_id)
            .ok_or_else(|| EditorError::Failed("先頭レイヤーが見つかりません".into()))?;
        Some(extract_unit(g, parsed, first_layer)?.entry_ports)
    } else {
        None
    };
    if let Some(entry_ports) = first_entry_ports {
        rewire_entry_ports(g, &entry_ports, PortRef::Node { id: new_id })?;
    } else {
        rewire_exit(g, root_chain.exit_consumer, PortRef::Node { id: new_id })?;
    }
    Ok(())
}

/// 背景（`ParsedTree.root_paint_node`）への非破壊描画・修正（M23 段 4。docs/editing.md §23.6）。
fn paint_on_background(
    editor: &Editor,
    st: &mut State,
    raw_actions: Vec<Json>,
    mode: ResolvedPaintMode,
) -> Result<Vec<NodeId>, EditorError> {
    if st.audio.is_some() {
        return Err(invalid("音声のエディタでは背景へ描画できません"));
    }
    let (base_snap, base_rev) = if mode.uses_current() {
        (st.session.current().clone(), st.session.rev())
    } else {
        (st.session.head().clone(), st.session.head_rev())
    };
    let g = base_snap.to_graph();
    let parsed = parse_graph(&g, st.output)
        .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
    let base_shapes = st.shapes_for(&base_snap);
    let base_plan = if st.plan_rev == base_rev {
        st.plan.clone()
    } else {
        editor
            .runtime
            .preview(|e| e.compile_snapshot(&base_snap, &base_shapes, Some(&st.plan)))
            .map_err(|e| EditorError::from_engine("計画を作れません", EngineError::Invalid(e)))?
    };

    if let Some(paint_id) = parsed.root_paint_node {
        if !parsed.root_paint_enabled {
            return Err(invalid(
                "背景の描画操作が無効になっているため描画できません。操作タブで有効に戻すか削除してください",
            ));
        }
        selection::ensure_downstream_identity(
            &base_plan,
            st.output,
            paint_id,
            "背景へ描画できません",
            "後ろに大きさや向きを変える操作があるため、キャンバス座標から背景へ描画できません",
        )?;
        let edit = Edit::AppendItems {
            node: paint_id,
            field: "actions".into(),
            items: raw_actions,
        };
        return apply_stream_edit(
            editor,
            st,
            StreamKind::Paint,
            PaintTarget::Background,
            edit,
            mode,
            "背景へ描画できません",
            None,
        );
    }

    let root_chain = parsed
        .chain(ChainTarget::Root)
        .ok_or_else(|| invalid("背景の接続先が見つかりません"))?
        .clone();
    if let Some(&first_id) = root_chain.items.first() {
        selection::ensure_downstream_identity_including(
            &base_plan,
            st.output,
            first_id,
            "背景へ描画できません",
            "後ろに大きさや向きを変える操作があるため、キャンバス座標から背景へ描画できません",
        )?;
    } else if base_plan.spine_space_chain(st.output).is_none() {
        return Err(invalid("背景へ描画できません"));
    }

    let v = editor
        .runtime
        .preview(|e| e.registry().current_version("paint.actions"))
        .ok_or_else(|| EditorError::Failed("paint.actions がありません".into()))?;
    let mut next_g = g;
    let p_id = push_node(
        &mut next_g,
        "paint.actions",
        v,
        vec![parsed.root_chain_entry],
        json!({ "actions": raw_actions }),
        None,
    )?;
    splice_after_root_preamble(&mut next_g, &parsed, p_id)?;
    prune_unreachable(&mut next_g, st.output);
    next_g
        .sort_dfs()
        .map_err(|e| EditorError::from_engine("背景描画の並びを整列できません", e))?;
    apply_stream_edit(
        editor,
        st,
        StreamKind::Paint,
        PaintTarget::Background,
        Edit::Replace { graph: next_g },
        mode,
        "背景へ描画できません",
        Some(p_id),
    )
}

/// 画素・画像レイヤー向け描画ルーティング（`LayerKind::Pixel`・`LayerKind::Image` 許可、
/// ロック／非表示／調整／グループ／下流幾何／拡大縮小済み分離グループ内は拒否）。
fn paint_on_layer(
    editor: &Editor,
    st: &mut State,
    layer_id: NodeId,
    raw_actions: Vec<Json>,
    mode: ResolvedPaintMode,
) -> Result<Vec<NodeId>, EditorError> {
    if st.audio.is_some() {
        return Err(invalid("音声のエディタではレイヤーへ描画できません"));
    }
    let (base_snap, base_rev) = if mode.uses_current() {
        (st.session.current().clone(), st.session.rev())
    } else {
        (st.session.head().clone(), st.session.head_rev())
    };
    let g = base_snap.to_graph();
    let parsed = parse_graph(&g, st.output)
        .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
    let layer = parsed
        .layer(layer_id)
        .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", layer_id.0)))?
        .clone();

    // 自身および全祖先（グループ・クリッピング基底）の実効ロック・実効可視を検査
    let mut check_id = Some(layer_id);
    let mut check_hops = 0usize;
    while let Some(cid) = check_id {
        check_hops += 1;
        if check_hops > parsed.layers.len() + 1 {
            break;
        }
        if let Some(cl) = parsed.layer(cid) {
            if cl.locked {
                return Err(invalid("ロックされたレイヤーには描画できません"));
            }
            if !cl.visible {
                return Err(invalid("非表示のレイヤーには描画できません"));
            }
            check_id = cl.parent;
        } else {
            break;
        }
    }

    if !matches!(layer.kind, LayerKind::Pixel | LayerKind::Image) {
        return Err(invalid(
            "直接描画できるのは背景・画素・画像レイヤーだけです（文字・図形・調整・グループレイヤーには描画できません）",
        ));
    }
    // 出力 0 座標系との整合を確認（Root 祖先より下流に幾何操作があれば不可）
    let base_shapes = st.shapes_for(&base_snap);
    let base_plan = if st.plan_rev == base_rev {
        st.plan.clone()
    } else {
        editor
            .runtime
            .preview(|e| e.compile_snapshot(&base_snap, &base_shapes, Some(&st.plan)))
            .map_err(|e| EditorError::from_engine("計画を作れません", EngineError::Invalid(e)))?
    };
    let root_ancestor = parsed.root_ancestor(layer_id).unwrap_or(layer_id);
    selection::ensure_downstream_identity(
        &base_plan,
        st.output,
        root_ancestor,
        "この文書へ描画できません",
        "後ろに大きさや向きを変える操作があるため、キャンバス座標からレイヤーへ描画できません",
    )?;

    // 累積オフセット（自身の本体位置 + 自身が「グループ内子」として属する祖先分離グループの本体位置）を算出。
    // `layer.effects` がある場合も本体位置（`body_offset`）で逆写像し、描画を効果より上流へ正確に落とす。
    let body_off = layer.body_offset()?;
    let mut ox = body_off.x;
    let mut oy = body_off.y;
    let mut cur_chain = layer.chain;
    let mut cur_parent = layer.parent;
    let mut hops = 0usize;
    while let Some(pid) = cur_parent {
        hops += 1;
        if hops > parsed.layers.len() + 1 {
            break;
        }
        if let Some(pl) = parsed.layer(pid) {
            if pl.kind == LayerKind::IsolatedGroup
                && matches!(cur_chain, ChainTarget::Group(gid) if gid == pid)
            {
                if pl.has_branch_transform() {
                    return Err(invalid(
                        "変形や拡大縮小されたグループ内のレイヤーへは直接描画できません",
                    ));
                }
                let p_off = pl.body_offset()?;
                ox = ox
                    .checked_add(p_off.x)
                    .ok_or_else(|| invalid("オフセット座標が範囲外です"))?;
                oy = oy
                    .checked_add(p_off.y)
                    .ok_or_else(|| invalid("オフセット座標が範囲外です"))?;
            }
            cur_chain = pl.chain;
            cur_parent = pl.parent;
        } else {
            break;
        }
    }

    // 非ゼロオフセット時のみ各 PaintAction を (-ox, -oy) 逆写像（delta は非シフト厳守）
    let shifted_actions = if ox != 0 || oy != 0 {
        shift_paint_actions(&raw_actions, -ox, -oy)?
    } else {
        raw_actions
    };

    let (consumer_node, consumer_port) = layer
        .content_consumer
        .or(layer.branch_consumer)
        .ok_or_else(|| EditorError::Failed("レイヤーのブランチ接続先がありません".into()))?;
    let branch_tail = layer
        .content_tail
        .or(layer.branch_tail)
        .ok_or_else(|| EditorError::Failed("レイヤーのブランチ出力がありません".into()))?;

    // ブランチ末尾が有効・排他の paint.actions ならそこへ O(1) AppendItems、
    // それ以外（空の image.blank / image.resize 直後 / Input(Fixed|Primary) 直後）はブランチ末尾（image.resize の下流！）へ新規 paint.actions を投入する
    let edit = if let Some(paint_id) = layer.paint_node {
        Edit::AppendItems {
            node: paint_id,
            field: "actions".into(),
            items: shifted_actions,
        }
    } else {
        let v = editor
            .runtime
            .preview(|e| e.registry().current_version("paint.actions"))
            .ok_or_else(|| EditorError::Failed("paint.actions がありません".into()))?;
        Edit::InsertSubgraph {
            nodes: vec![SubgraphNode {
                op: "paint.actions".into(),
                v,
                params: json!({ "actions": shifted_actions }),
                inputs: vec![selection::port_to_subgraph(branch_tail)],
                seed: None,
                enabled: true,
            }],
            splice: Some(SubgraphSplice::NodeInput {
                node: consumer_node,
                input_index: consumer_port,
                new_index: 0,
            }),
        }
    };

    apply_stream_edit(
        editor,
        st,
        StreamKind::Paint,
        PaintTarget::Layer(layer_id),
        edit,
        mode,
        "レイヤーへ描画できません",
        None,
    )
}

fn shift_paint_actions(raw: &[Json], dx: i64, dy: i64) -> Result<Vec<Json>, EditorError> {
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        let mut action: PaintAction = serde_json::from_value(item.clone())
            .map_err(|e| invalid(format!("描画の動作が正しくありません: {e}")))?;
        if dx != 0 || dy != 0 {
            match &mut action {
                PaintAction::Stroke { points, .. } => {
                    for pt in &mut points.0 {
                        let nx =
                            pt.x.checked_add(dx)
                                .filter(|&v| coord_ok(v))
                                .ok_or_else(|| invalid("描画座標が範囲外です"))?;
                        let ny =
                            pt.y.checked_add(dy)
                                .filter(|&v| coord_ok(v))
                                .ok_or_else(|| invalid("描画座標が範囲外です"))?;
                        pt.x = nx;
                        pt.y = ny;
                    }
                }
                PaintAction::Fill { at, .. } => {
                    let nx =
                        at.x.checked_add(dx)
                            .filter(|&v| coord_ok(v))
                            .ok_or_else(|| invalid("塗りつぶし座標が範囲外です"))?;
                    let ny =
                        at.y.checked_add(dy)
                            .filter(|&v| coord_ok(v))
                            .ok_or_else(|| invalid("塗りつぶし座標が範囲外です"))?;
                    at.x = nx;
                    at.y = ny;
                }
                PaintAction::SoftStroke { points, .. } => {
                    let fdx = dx
                        .checked_mul(kura_engine::geom::FIXED_SCALE)
                        .ok_or_else(|| invalid("描画座標が範囲外です"))?;
                    let fdy = dy
                        .checked_mul(kura_engine::geom::FIXED_SCALE)
                        .ok_or_else(|| invalid("描画座標が範囲外です"))?;
                    for pt in &mut points.0 {
                        let nx =
                            pt.x.checked_add(fdx)
                                .filter(|&v| kura_engine::geom::fixed_coord_ok(v))
                                .ok_or_else(|| invalid("描画座標が範囲外です"))?;
                        let ny =
                            pt.y.checked_add(fdy)
                                .filter(|&v| kura_engine::geom::fixed_coord_ok(v))
                                .ok_or_else(|| invalid("描画座標が範囲外です"))?;
                        pt.x = nx;
                        pt.y = ny;
                    }
                }
                PaintAction::Gradient { start, end, .. } => {
                    let fdx = dx
                        .checked_mul(kura_engine::geom::FIXED_SCALE)
                        .ok_or_else(|| invalid("グラデーション座標が範囲外です"))?;
                    let fdy = dy
                        .checked_mul(kura_engine::geom::FIXED_SCALE)
                        .ok_or_else(|| invalid("グラデーション座標が範囲外です"))?;
                    for pt in [start, end] {
                        let nx =
                            pt.x.checked_add(fdx)
                                .filter(|&v| kura_engine::geom::fixed_coord_ok(v))
                                .ok_or_else(|| invalid("グラデーション座標が範囲外です"))?;
                        let ny =
                            pt.y.checked_add(fdy)
                                .filter(|&v| kura_engine::geom::fixed_coord_ok(v))
                                .ok_or_else(|| invalid("グラデーション座標が範囲外です"))?;
                        pt.x = nx;
                        pt.y = ny;
                    }
                }
                PaintAction::Retouch {
                    points, prev_dab, ..
                } => {
                    // 絶対座標（points / prev_dab）のみ逆写像し、相対ベクトル（Clone.delta / Heal::Source.delta）は絶対にシフトしない
                    let fdx = dx
                        .checked_mul(kura_engine::geom::FIXED_SCALE)
                        .ok_or_else(|| invalid("修正座標が範囲外です"))?;
                    let fdy = dy
                        .checked_mul(kura_engine::geom::FIXED_SCALE)
                        .ok_or_else(|| invalid("修正座標が範囲外です"))?;
                    for pt in &mut points.0 {
                        let nx =
                            pt.x.checked_add(fdx)
                                .filter(|&v| kura_engine::geom::fixed_coord_ok(v))
                                .ok_or_else(|| invalid("修正座標が範囲外です"))?;
                        let ny =
                            pt.y.checked_add(fdy)
                                .filter(|&v| kura_engine::geom::fixed_coord_ok(v))
                                .ok_or_else(|| invalid("修正座標が範囲外です"))?;
                        pt.x = nx;
                        pt.y = ny;
                    }
                    if let Some(pd) = prev_dab {
                        let nx =
                            pd.x.checked_add(fdx)
                                .filter(|&v| kura_engine::geom::fixed_coord_ok(v))
                                .ok_or_else(|| invalid("修正座標が範囲外です"))?;
                        let ny =
                            pd.y.checked_add(fdy)
                                .filter(|&v| kura_engine::geom::fixed_coord_ok(v))
                                .ok_or_else(|| invalid("修正座標が範囲外です"))?;
                        pd.x = nx;
                        pd.y = ny;
                    }
                }
            }
        }
        let val = serde_json::to_value(&action)
            .map_err(|e| EditorError::Failed(format!("描画動作を直列化できません: {e}")))?;
        out.push(val);
    }
    Ok(out)
}
