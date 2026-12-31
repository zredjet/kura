//! レイヤー結合（下のレイヤーと結合・選択レイヤー結合）・画像統合（平坦化）と
//! セッション一時固定ブロブの厳密 GC（M22 段 2。docs/editing.md §22.3、監査 C4）。
//!
//! - 対象部分木を現在の作業色空間・8/16 ビット深度で決定的に描画し、`png-kura-enc/1`（可逆 PNG、作業色空間 ICC 付き）で
//!   エンコードして `blobs` 台帳・CAS へ登録し、1 Undo 単位で置換する。
//! - セッション中は `st.ephemeral_fixed_blobs` で追跡し、以下全経路で **`unreferenced == 0`** を保証する：
//!   1. 結合直後に下書きを即時フラッシュして `edit_draft_blobs` へ紐づける（クラッシュ窓ゼロ）。
//!   2. Undo 後に別編集で Redo ブランチが切り捨てられた瞬間に `fixed_pool`・`blobs`・`files/` から即時解放する。
//!   3. Undo → Redo → 保存／下書き時は、`fixed_pool` の値から `png-kura-enc/1` で決定的に再登録して透過復帰する。
//!   4. 未保存クローズ・下書き破棄時は `autosave.close()` 完了後に未参照一時ブロブを `ledger::release` で即解放する。
//!   5. 上書き保存時は `item_version_inputs` が自動的に保護を引き継ぎ、将来のバージョン削除／ゴミ箱空にしで解放される。

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Cursor, Write};
use std::sync::Arc;

use kura_engine::codec::CodecSet;
use kura_engine::doc::{
    DecodeOptions, FormatChoice, Graph, InputId, InputRole as DocRole, InputSlot, LayerRole, Node,
    NodeId, NodeMeta, PortRef,
};
use kura_engine::geom::IPoint;
use kura_engine::imaging::color::standard_icc;
use kura_engine::imaging::pixels::is_gray;
use kura_engine::ops::layer::blend::{BlendParams, LayerBlendMode, LayerComposite};
use kura_engine::render::InputValue;
use kura_engine::render::cache::FingerprintedInput;
use kura_engine::render::estimate::{EstimateSpec, Source};
use kura_engine::session::{CommitMode, Edit};
use kura_engine::value::{Image, PixelFormat, Value};
use kura_engine::{Digest, EngineError, Monitor, NoMonitor, Shape};
use serde_json::json;

use super::ops::canvas_blank_spec;
use super::tree::{ChainExit, extract_unit, parse_graph, prune_unreachable};
use super::{ChainTarget, LayerKind, LayerMode};
use crate::edit::anchors;
use crate::edit::editor::histogram::{admit_err, plan_inputs};
use crate::edit::editor::{
    Editor, EditorEnv, EditorError, LoadedFixed, State, commit_doc_checked,
    register_fixed_external, settle,
};
use crate::import::place::{Staged, place};
use crate::library::{Library, hex, ledger};
use crate::time::now_ms;

fn invalid(msg: impl Into<String>) -> EditorError {
    EditorError::Invalid {
        message: msg.into(),
        issues: Vec::new(),
    }
}

/// `Step::MergeDown`：指定レイヤーを直下のレイヤー（または背景）と 1 Undo 単位で結合する。
pub(in crate::edit::editor) fn merge_down(
    env: &EditorEnv<'_>,
    editor: &Editor,
    st: &mut State,
    layer_id: NodeId,
    mon: &dyn Monitor,
) -> Result<Vec<NodeId>, EditorError> {
    if editor.recipe.is_some() {
        return Err(invalid("レシピの見本ではレイヤーを結合できません"));
    }
    let blank_spec = canvas_blank_spec(st)?;
    let g_head = st.session.head().to_graph();
    let parsed = parse_graph(&g_head, st.output)
        .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
    let top = parsed
        .layer(layer_id)
        .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", layer_id.0)))?
        .clone();
    if top.clipped {
        return Err(invalid(
            "クリップされた子レイヤーは単体で下と結合できません（基底レイヤーを結合するか、クリッピングを解除してください）",
        ));
    }
    if parsed.subtree_has_locked(layer_id) {
        return Err(invalid("ロックされたレイヤーは結合できません"));
    }
    let chain = parsed
        .chain(top.chain)
        .ok_or_else(|| EditorError::Failed("所属チェーンが見つかりません".into()))?
        .clone();

    // ケース A：Root 先頭（index == 0）→ 背景へ結合（root_input .. top を平坦化）
    if top.chain == ChainTarget::Root && top.index_in_chain == 0 {
        let mut sub_g = g_head.clone();
        if let Some(out) = sub_g.outputs.iter_mut().find(|o| o.id == st.output) {
            out.from = PortRef::Node { id: layer_id };
            out.quantize = None;
            out.format = FormatChoice::Keep;
        }
        prune_unreachable(&mut sub_g, st.output);
        sub_g
            .sort_dfs()
            .map_err(|e| EditorError::from_engine("結合用グラフを整列できません", e))?;

        let rendered = render_subgraph_full(editor, st, &sub_g, mon)?;
        let baked = bake_and_register_ephemeral(env.library, editor, st, rendered)?;

        let commit_res = (|| -> Result<Vec<NodeId>, EditorError> {
            let mut next_g = g_head;
            let fixed_in_id = ensure_fixed_slot(&mut next_g, baked.hash)?;
            let new_root = PortRef::Input { id: fixed_in_id };
            if chain.items.len() > 1 {
                let next_id = chain.items[1];
                let next_layer = parsed
                    .layer(next_id)
                    .ok_or_else(|| EditorError::Failed("次のレイヤーが見つかりません".into()))?;
                let next_unit = extract_unit(&next_g, &parsed, next_layer)?;
                rewire_entries(&mut next_g, &next_unit.entry_ports, new_root);
            } else if let Some(out) = next_g.outputs.iter_mut().find(|o| o.id == st.output) {
                out.from = new_root;
            }
            prune_unreachable(&mut next_g, st.output);
            next_g
                .sort_dfs()
                .map_err(|e| EditorError::from_engine("結合後の文書を整列できません", e))?;
            editor
                .runtime
                .preview(|e| {
                    commit_doc_checked(e, st, Edit::Replace { graph: next_g }, CommitMode::Step)
                })
                .map_err(|e| EditorError::from_engine("背景との結合を適用できません", e))?;
            Ok(Vec::new())
        })();
        if commit_res.is_err() {
            rollback_baked(env.library, st, &baked);
        }
        return commit_res;
    }

    // ケース B：同じチェーンの直下レイヤーと結合
    if top.index_in_chain == 0 {
        return Err(invalid("このレイヤーの下に結合できるレイヤーがありません"));
    }
    if top.selection_transform {
        return Err(invalid(
            "選択部分の変形は直下のレイヤーと直接結合できません（画像を統合または背景との結合を使ってください）",
        ));
    }
    let bottom_id = chain.items[top.index_in_chain - 1];
    let bottom = parsed
        .layer(bottom_id)
        .ok_or_else(|| EditorError::Failed("下のレイヤーが見つかりません".into()))?
        .clone();
    if parsed.subtree_has_locked(bottom_id) {
        return Err(invalid("下のレイヤーがロックされているため結合できません"));
    }
    if matches!(
        bottom.kind,
        LayerKind::Adjustment | LayerKind::PassThroughGroup
    ) {
        return Err(invalid(
            "調整レイヤーや通過グループの上へ直接結合できません（画像を統合またはグループ化を使ってください）",
        ));
    }

    let bottom_unit = extract_unit(&g_head, &parsed, &bottom)?;
    let _top_unit = extract_unit(&g_head, &parsed, &top)?;

    // 透明キャンバス B_merge 上に [bottom, top] を描く部分木を構築
    let mut sub_g = g_head.clone();
    let b_merge_id = push_blank(&mut sub_g, blank_spec)?;
    rewire_entries(
        &mut sub_g,
        &bottom_unit.entry_ports,
        PortRef::Node { id: b_merge_id },
    );

    // 下レイヤーが表示中かつ非通常合成なら通常/不透明度 1.0 で下地へ描き、結果レイヤーに下レイヤーの合成モード・不透明度を引き継ぐ
    let (out_mode, out_opacity) = if !bottom.visible {
        (LayerBlendMode::Normal, 1.0)
    } else {
        match bottom.mode {
            LayerMode::Blend(LayerBlendMode::Normal) => (LayerBlendMode::Normal, 1.0),
            LayerMode::Blend(m) => {
                if let Some(bn) = sub_g.nodes.iter_mut().find(|n| n.id == bottom_id) {
                    let bp: BlendParams =
                        serde_json::from_value(bn.params.clone()).map_err(|e| {
                            EditorError::Failed(format!("layer.blend の引数を読めません: {e}"))
                        })?;
                    bn.v = 2;
                    bn.params = serde_json::to_value(BlendParams {
                        mode: LayerBlendMode::Normal,
                        opacity: 1.0,
                        offset: bp.offset,
                        composite: LayerComposite::Over,
                    })
                    .map_err(|e| EditorError::Failed(format!("引数を直列化できません: {e}")))?;
                }
                (m, bottom.opacity)
            }
            LayerMode::PassThrough => (LayerBlendMode::Normal, 1.0),
        }
    };

    if let Some(out) = sub_g.outputs.iter_mut().find(|o| o.id == st.output) {
        out.from = PortRef::Node { id: layer_id };
        out.quantize = None;
        out.format = FormatChoice::Keep;
    }
    prune_unreachable(&mut sub_g, st.output);
    sub_g
        .sort_dfs()
        .map_err(|e| EditorError::from_engine("結合用グラフを整列できません", e))?;

    let rendered = render_subgraph_full(editor, st, &sub_g, mon)?;
    let baked = bake_and_register_ephemeral(env.library, editor, st, rendered)?;

    let commit_res = (|| -> Result<Vec<NodeId>, EditorError> {
        let mut next_g = g_head;
        let fixed_in_id = ensure_fixed_slot(&mut next_g, baked.hash)?;
        let merged_id = NodeId(next_g.next_id);
        if next_g.next_id >= kura_engine::doc::MAX_USER_NODE_ID {
            return Err(EditorError::TooLarge("ノードの ID を使い切りました".into()));
        }
        next_g.next_id += 1;
        let composite = if matches!(top.chain, ChainTarget::Clip(_)) {
            LayerComposite::Atop
        } else {
            LayerComposite::Over
        };
        let meta = NodeMeta::normalize(
            Some(NodeMeta {
                name: bottom.name.clone().or_else(|| top.name.clone()),
                locked: false,
                role: Some(LayerRole::Pixel),
            }),
            merged_id,
        )
        .map_err(|issue| EditorError::Invalid {
            message: issue.message.clone(),
            issues: vec![issue],
        })?;
        next_g.nodes.push(Node {
            id: merged_id,
            op: "layer.blend".into(),
            v: 2,
            params: serde_json::to_value(BlendParams {
                mode: out_mode,
                opacity: out_opacity,
                offset: IPoint { x: 0, y: 0 },
                composite,
            })
            .map_err(|e| EditorError::Failed(format!("引数を直列化できません: {e}")))?,
            inputs: vec![bottom.prev, PortRef::Input { id: fixed_in_id }],
            seed: u64::from(merged_id.0),
            enabled: true,
            meta,
        });

        let merged_port = PortRef::Node { id: merged_id };
        if top.index_in_chain + 1 < chain.items.len() {
            let next_id = chain.items[top.index_in_chain + 1];
            let next_layer = parsed
                .layer(next_id)
                .ok_or_else(|| EditorError::Failed("次のレイヤーが見つかりません".into()))?;
            let next_unit = extract_unit(&next_g, &parsed, next_layer)?;
            rewire_entries(&mut next_g, &next_unit.entry_ports, merged_port);
        } else {
            rewire_chain_exit(&mut next_g, chain.exit_consumer, merged_port)?;
        }

        prune_unreachable(&mut next_g, st.output);
        next_g
            .sort_dfs()
            .map_err(|e| EditorError::from_engine("結合後の文書を整列できません", e))?;
        editor
            .runtime
            .preview(|e| {
                commit_doc_checked(e, st, Edit::Replace { graph: next_g }, CommitMode::Step)
            })
            .map_err(|e| EditorError::from_engine("レイヤー結合を適用できません", e))?;
        Ok(vec![merged_id])
    })();
    if commit_res.is_err() {
        rollback_baked(env.library, st, &baked);
    }
    commit_res
}

/// `Step::MergeLayers`：同一チェーン上の 2 つ以上の選択レイヤーを 1 枚の画素レイヤーへ 1 Undo 単位で結合する。
pub(in crate::edit::editor) fn merge_layers(
    env: &EditorEnv<'_>,
    editor: &Editor,
    st: &mut State,
    layer_ids: Vec<NodeId>,
    mon: &dyn Monitor,
) -> Result<Vec<NodeId>, EditorError> {
    if editor.recipe.is_some() {
        return Err(invalid("レシピの見本ではレイヤーを結合できません"));
    }
    let unique: BTreeSet<NodeId> = layer_ids.into_iter().collect();
    if unique.len() < 2 {
        return Err(invalid("結合するレイヤーを 2 つ以上選んでください"));
    }
    let blank_spec = canvas_blank_spec(st)?;
    let g_head = st.session.head().to_graph();
    let parsed = parse_graph(&g_head, st.output)
        .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;

    let mut target_chain: Option<ChainTarget> = None;
    let mut ordered: Vec<(usize, NodeId)> = Vec::with_capacity(unique.len());
    for &id in &unique {
        let l = parsed
            .layer(id)
            .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", id.0)))?;
        if parsed.subtree_has_locked(id) {
            return Err(invalid("ロックされたレイヤーは結合できません"));
        }
        if matches!(l.kind, LayerKind::Adjustment | LayerKind::PassThroughGroup) {
            return Err(invalid(
                "調整レイヤーや通過グループを含む選択結合はできません（画像を統合またはグループ化を使ってください）",
            ));
        }
        if let Some(c) = target_chain {
            if c != l.chain {
                return Err(invalid(
                    "異なる階層のレイヤーを一度に結合することはできません",
                ));
            }
        } else {
            target_chain = Some(l.chain);
        }
        ordered.push((l.index_in_chain, id));
    }
    ordered.sort_by_key(|&(idx, _)| idx);
    let chain_target = target_chain.ok_or_else(|| invalid("結合するレイヤーがありません"))?;

    // 透明下地 B_merge の上へ選択レイヤーだけを背面→前面で繋いだ部分グラフを描画
    let mut sub_g = g_head.clone();
    let b_merge_id = push_blank(&mut sub_g, blank_spec)?;
    let mut cur = PortRef::Node { id: b_merge_id };
    for &(_, id) in &ordered {
        let l = parsed
            .layer(id)
            .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", id.0)))?;
        let unit = extract_unit(&g_head, &parsed, l)?;
        rewire_entries(&mut sub_g, &unit.entry_ports, cur);
        if matches!(chain_target, ChainTarget::Clip(_))
            && let Some(n) = sub_g.nodes.iter_mut().find(|n| n.id == id)
            && n.op == "layer.blend"
        {
            let bp: BlendParams = serde_json::from_value(n.params.clone())
                .map_err(|e| EditorError::Failed(format!("引数を読めません: {e}")))?;
            n.v = 2;
            n.params = serde_json::to_value(BlendParams {
                composite: LayerComposite::Over,
                ..bp
            })
            .map_err(|e| EditorError::Failed(format!("引数を直列化できません: {e}")))?;
        }
        cur = PortRef::Node { id };
    }
    if let Some(out) = sub_g.outputs.iter_mut().find(|o| o.id == st.output) {
        out.from = cur;
        out.quantize = None;
        out.format = FormatChoice::Keep;
    }
    prune_unreachable(&mut sub_g, st.output);
    sub_g
        .sort_dfs()
        .map_err(|e| EditorError::from_engine("選択結合グラフを整列できません", e))?;

    let rendered = render_subgraph_full(editor, st, &sub_g, mon)?;
    let baked = bake_and_register_ephemeral(env.library, editor, st, rendered)?;

    let commit_res = (|| -> Result<Vec<NodeId>, EditorError> {
        let mut next_g = g_head;
        let top_orig_idx = ordered.last().map_or(0, |&(i, _)| i);
        let top_name = ordered
            .last()
            .and_then(|&(_, id)| parsed.layer(id))
            .and_then(|l| l.name.clone());
        let insert_idx = top_orig_idx + 1 - ordered.len();

        // 選択レイヤーをすべて元のチェーンから切り離す
        let mut units_to_drop = BTreeSet::new();
        for &(_, id) in &ordered {
            let p_cur = parse_graph(&next_g, st.output)
                .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
            let l = p_cur
                .layer(id)
                .ok_or_else(|| EditorError::Failed("結合対象が見つかりません".into()))?
                .clone();
            let ch = p_cur
                .chain(l.chain)
                .ok_or_else(|| EditorError::Failed("チェーンが見つかりません".into()))?
                .clone();
            let u = extract_unit(&next_g, &p_cur, &l)?;
            if l.index_in_chain + 1 < ch.items.len() {
                let next_id = ch.items[l.index_in_chain + 1];
                let nl = p_cur
                    .layer(next_id)
                    .ok_or_else(|| EditorError::Failed("次レイヤーが見つかりません".into()))?;
                let nu = extract_unit(&next_g, &p_cur, nl)?;
                rewire_entries(&mut next_g, &nu.entry_ports, l.prev);
            } else {
                rewire_chain_exit(&mut next_g, ch.exit_consumer, l.prev)?;
            }
            units_to_drop.extend(u.nodes);
        }
        next_g.nodes.retain(|n| !units_to_drop.contains(&n.id));

        // 結合済み画素レイヤーを作成し insert_idx へ挿入
        let fixed_in_id = ensure_fixed_slot(&mut next_g, baked.hash)?;
        let merged_id = NodeId(next_g.next_id);
        if next_g.next_id >= kura_engine::doc::MAX_USER_NODE_ID {
            return Err(EditorError::TooLarge("ノードの ID を使い切りました".into()));
        }
        next_g.next_id += 1;
        let composite = if matches!(chain_target, ChainTarget::Clip(_)) {
            LayerComposite::Atop
        } else {
            LayerComposite::Over
        };
        let meta = NodeMeta::normalize(
            Some(NodeMeta {
                name: top_name.or_else(|| Some("結合したレイヤー".into())),
                locked: false,
                role: Some(LayerRole::Pixel),
            }),
            merged_id,
        )
        .map_err(|issue| EditorError::Invalid {
            message: issue.message.clone(),
            issues: vec![issue],
        })?;

        let p_after = parse_graph(&next_g, st.output)
            .ok_or_else(|| invalid("結合後のチェーンを解析できません"))?;
        let dest_chain = p_after
            .chain(chain_target)
            .ok_or_else(|| EditorError::Failed("挿入先のチェーンが見つかりません".into()))?
            .clone();
        let dest_prev = if insert_idx == 0 {
            dest_chain.entry
        } else {
            PortRef::Node {
                id: dest_chain.items[insert_idx - 1],
            }
        };
        next_g.nodes.push(Node {
            id: merged_id,
            op: "layer.blend".into(),
            v: 2,
            params: serde_json::to_value(BlendParams {
                mode: LayerBlendMode::Normal,
                opacity: 1.0,
                offset: IPoint { x: 0, y: 0 },
                composite,
            })
            .map_err(|e| EditorError::Failed(format!("引数を直列化できません: {e}")))?,
            inputs: vec![dest_prev, PortRef::Input { id: fixed_in_id }],
            seed: u64::from(merged_id.0),
            enabled: true,
            meta,
        });
        let merged_port = PortRef::Node { id: merged_id };
        if insert_idx < dest_chain.items.len() {
            let next_id = dest_chain.items[insert_idx];
            let nl = p_after
                .layer(next_id)
                .ok_or_else(|| EditorError::Failed("挿入先の次レイヤーがありません".into()))?;
            let nu = extract_unit(&next_g, &p_after, nl)?;
            rewire_entries(&mut next_g, &nu.entry_ports, merged_port);
        } else {
            rewire_chain_exit(&mut next_g, dest_chain.exit_consumer, merged_port)?;
        }

        prune_unreachable(&mut next_g, st.output);
        next_g
            .sort_dfs()
            .map_err(|e| EditorError::from_engine("選択結合後の文書を整列できません", e))?;
        editor
            .runtime
            .preview(|e| {
                commit_doc_checked(e, st, Edit::Replace { graph: next_g }, CommitMode::Step)
            })
            .map_err(|e| EditorError::from_engine("選択レイヤーの結合を適用できません", e))?;
        Ok(vec![merged_id])
    })();
    if commit_res.is_err() {
        rollback_baked(env.library, st, &baked);
    }
    commit_res
}

/// `Step::FlattenLayers`：文書全体を現在の作業色空間・8/16 ビット深度で平坦化し、
/// 1 枚の可逆 PNG 固定素材を読む単一出力文書へ 1 Undo 単位で置換する。
pub(in crate::edit::editor) fn flatten_layers(
    env: &EditorEnv<'_>,
    editor: &Editor,
    st: &mut State,
    mon: &dyn Monitor,
) -> Result<Vec<NodeId>, EditorError> {
    if editor.recipe.is_some() {
        return Err(invalid("レシピの見本では画像を統合できません"));
    }
    let _ = canvas_blank_spec(st)?;
    let g_head = st.session.head().to_graph();
    if g_head.nodes.is_empty() {
        return Err(invalid("統合するレイヤーがありません"));
    }
    let parsed = parse_graph(&g_head, st.output)
        .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
    if parsed.layers.iter().any(|l| l.locked) {
        return Err(invalid(
            "ロックされたレイヤーがあるため画像を統合できません（先にロックを外してください）",
        ));
    }

    let mut sub_g = g_head.clone();
    if let Some(out) = sub_g.outputs.iter_mut().find(|o| o.id == st.output) {
        out.quantize = None;
        out.format = FormatChoice::Keep;
    }
    let rendered = render_subgraph_full(editor, st, &sub_g, mon)?;
    let baked = bake_and_register_ephemeral(env.library, editor, st, rendered)?;

    let commit_res = (|| -> Result<Vec<NodeId>, EditorError> {
        let mut next_g = g_head;
        let fixed_in_id = ensure_fixed_slot(&mut next_g, baked.hash)?;
        next_g.nodes.clear();
        if let Some(out) = next_g.outputs.iter_mut().find(|o| o.id == st.output) {
            out.from = PortRef::Input { id: fixed_in_id };
        }
        prune_unreachable(&mut next_g, st.output);
        editor
            .runtime
            .preview(|e| {
                commit_doc_checked(e, st, Edit::Replace { graph: next_g }, CommitMode::Step)
            })
            .map_err(|e| EditorError::from_engine("画像の統合を適用できません", e))?;
        Ok(Vec::new())
    })();
    if commit_res.is_err() {
        rollback_baked(env.library, st, &baked);
    }
    commit_res
}

// ===== 描画・可逆 PNG エンコード・一時固定ブロブ台帳登録・厳密 GC =====

struct BakedEphemeral {
    hash: Digest,
    pool_key: (Digest, [u8; 32]),
    inserted_into_pool: bool,
    inserted_ephemeral: bool,
}

fn push_blank(g: &mut Graph, (w, h, fmt): (u32, u32, PixelFormat)) -> Result<NodeId, EditorError> {
    if g.next_id >= kura_engine::doc::MAX_USER_NODE_ID {
        return Err(EditorError::TooLarge("ノードの ID を使い切りました".into()));
    }
    let id = NodeId(g.next_id);
    g.next_id += 1;
    let fmt_str = match fmt {
        PixelFormat::Rgba16 => "rgba16",
        _ => "rgba8",
    };
    g.nodes.push(Node {
        id,
        op: "image.blank".into(),
        v: 1,
        params: json!({
            "width": w,
            "height": h,
            "format": fmt_str,
            "color": [0, 0, 0, 0],
        }),
        inputs: Vec::new(),
        seed: u64::from(id.0),
        enabled: true,
        meta: None,
    });
    Ok(id)
}

fn rewire_entries(g: &mut Graph, entries: &[(NodeId, usize)], new_port: PortRef) {
    for &(nid, port) in entries {
        if let Some(n) = g.nodes.iter_mut().find(|n| n.id == nid)
            && let Some(slot) = n.inputs.get_mut(port)
        {
            *slot = new_port;
        }
    }
}

fn rewire_chain_exit(g: &mut Graph, exit: ChainExit, new_port: PortRef) -> Result<(), EditorError> {
    match exit {
        ChainExit::Output(oid) => {
            let o = g
                .outputs
                .iter_mut()
                .find(|o| o.id == oid)
                .ok_or_else(|| EditorError::Failed("出力がありません".into()))?;
            o.from = new_port;
            Ok(())
        }
        ChainExit::NodeInput { node, port } => {
            let n = g
                .nodes
                .iter_mut()
                .find(|n| n.id == node)
                .ok_or_else(|| EditorError::Failed("接続先ノードがありません".into()))?;
            let slot = n
                .inputs
                .get_mut(port)
                .ok_or_else(|| EditorError::Failed("接続先ポートがありません".into()))?;
            *slot = new_port;
            Ok(())
        }
    }
}

fn ensure_fixed_slot(g: &mut Graph, hash: Digest) -> Result<InputId, EditorError> {
    let role = DocRole::Fixed { hash };
    let decode = DecodeOptions::default();
    if let Some(slot) = g
        .inputs
        .iter()
        .find(|s| s.role == role && s.decode == decode)
    {
        return Ok(slot.id);
    }
    let next = g
        .inputs
        .iter()
        .map(|s| s.id.0)
        .max()
        .map_or(Some(0), |m| m.checked_add(1))
        .ok_or_else(|| EditorError::TooLarge("入力スロットの ID を使い切りました".into()))?;
    let id = InputId(next);
    g.inputs.push(InputSlot { id, role, decode });
    Ok(id)
}

/// 部分木グラフ `sub_g` を等倍で予算承認→決定的描画し、作業色空間 ICC を整えた `Value::Image` を返す。
fn render_subgraph_full(
    editor: &Editor,
    st: &mut State,
    sub_g: &Graph,
    mon: &dyn Monitor,
) -> Result<Value, EditorError> {
    let head_shapes = st.shapes_for(st.session.head());
    let shapes: BTreeMap<InputId, Shape> = sub_g
        .inputs
        .iter()
        .filter_map(|s| head_shapes.get(&s.id).map(|&sh| (s.id, sh)))
        .collect();
    let sub_plan = editor
        .runtime
        .preview(|e| e.compile(sub_g, &shapes))
        .map_err(|issues| {
            EditorError::from_engine("結合用の計画を作れません", EngineError::Invalid(issues))
        })?;
    let head_inputs = st.fingerprinted_inputs_for(st.session.head());
    let sub_fp_inputs = plan_inputs(&sub_plan, &head_inputs);
    let spec = EstimateSpec::new(0).all_inputs(&sub_plan, Source::Held);
    if let Err(e) = editor.runtime.admit_preview(
        &sub_plan,
        spec.clone(),
        &sub_fp_inputs,
        &mut st.cache,
        &mut st.lease,
    ) {
        return Err(admit_err(editor, &sub_plan, spec, st, e));
    }
    let raw_inputs: BTreeMap<InputId, InputValue> = sub_fp_inputs
        .iter()
        .map(|(&id, fp)| {
            (
                id,
                InputValue {
                    value: fp.value.clone(),
                    source: fp.source,
                },
            )
        })
        .collect();
    let rendered = editor
        .runtime
        .preview(|e| e.render(&sub_plan, &raw_inputs, mon));
    settle(st);
    let out = rendered
        .map_err(|e| EditorError::from_engine("結合対象のレイヤーを描画できません", e))?
        .outputs
        .into_iter()
        .find(|o| o.id == st.output)
        .map(|o| o.value)
        .ok_or_else(|| EditorError::Failed("結合結果の出力がありません".into()))?;

    // 作業色空間が設定されており、透明 image.blank 下地で ICC が落ちていた場合は作業色空間 ICC を明示付与する。
    // また PNG 往復で変わり得る EXIF/XMP/テキストは落とし、ICC と DPI（pHYs 往復正規化済み）のみ保持することで、
    // 再読み込み時に色空間変換が二重に走らず、Undo→Redo 再登録時も決定的に同一ハッシュになることを保証する。
    let Value::Image(img) = out else {
        return Err(invalid("結合結果が 1 枚の画像ではありません"));
    };
    let icc = if let Some(ws) = sub_g.working_color_space
        && !is_gray(img.px.format())
    {
        Some(standard_icc(ws.into()).clone())
    } else {
        img.meta.icc.clone()
    };
    let dpi = img.meta.dpi.map(|(x, y)| {
        let norm = |d: u32| {
            let ppm = u32::try_from((u64::from(d) * 10_000 + 127) / 254).unwrap_or(u32::MAX);
            u32::try_from((u64::from(ppm) * 254 + 5_000) / 10_000).unwrap_or(u32::MAX)
        };
        (norm(x), norm(y))
    });
    let meta = kura_engine::value::ImageMeta {
        icc,
        dpi,
        ..kura_engine::value::ImageMeta::default()
    };
    Ok(Value::Image(Arc::new(Image {
        px: img.px.clone(),
        meta,
    })))
}

/// 値を `png-kura-enc/1` で可逆 PNG 化して CAS＋`blobs` 台帳へ安全登録し、
/// `png-rs-dec/2` で読み直して `fixed_pool`・`ephemeral_fixed_blobs` へ登録する。
fn bake_and_register_ephemeral(
    library: &Library,
    editor: &Editor,
    st: &mut State,
    value: Value,
) -> Result<BakedEphemeral, EditorError> {
    let png_bytes = editor
        .runtime
        .preview(|_| {
            editor
                .codecs
                .encode_bytes(&value, "png", &json!({}), &NoMonitor)
        })
        .map_err(|e| EditorError::from_engine("結合結果を可逆 PNG へエンコードできません", e))?
        .0;
    let (hash, blob_id, created_new_blob) = place_ephemeral_bytes(library, "png", &png_bytes)?;

    // `save.rs` / `open` と 1 ビット同一の DecodeStamp・Value になるよう自前デコーダで読み直す
    let limits = editor.runtime.preview(|e| e.limits().clone());
    let (decoded_val, decoded_stamp) = editor
        .runtime
        .preview(|_| {
            editor.codecs.decode(
                &mut Cursor::new(&png_bytes),
                "png",
                &DecodeOptions::default(),
                &limits,
                &NoMonitor,
            )
        })
        .map_err(|e| EditorError::from_engine("結合した PNG を読み直せません", e))?;

    let opt_digest = anchors::options_digest(&DecodeOptions::default())?;
    let pool_key = (hash, opt_digest);
    let inserted_into_pool = if !st.fixed_pool.contains_key(&pool_key) {
        let shape = decoded_val.shape();
        let fp_input = FingerprintedInput::decoded(decoded_val, hash, &decoded_stamp);
        if let Err(err) = register_fixed_external(st, &editor.runtime, &fp_input.value) {
            if created_new_blob {
                release_ephemeral_blobs(library, &[hash]);
            }
            return Err(err);
        }
        st.fixed_pool.insert(
            pool_key,
            LoadedFixed {
                input: fp_input,
                shape,
                blob_id,
                format: "png",
            },
        );
        true
    } else {
        false
    };

    let inserted_ephemeral = if created_new_blob && !st.ephemeral_fixed_blobs.contains_key(&hash) {
        st.ephemeral_fixed_blobs.insert(
            hash,
            crate::edit::editor::EphemeralBlobOrigin {
                created_in_session: true,
            },
        );
        true
    } else {
        if let Some(origin) = st.ephemeral_fixed_blobs.get_mut(&hash) {
            origin.created_in_session = true;
        }
        false
    };

    Ok(BakedEphemeral {
        hash,
        pool_key,
        inserted_into_pool,
        inserted_ephemeral,
    })
}

fn rollback_baked(library: &Library, st: &mut State, baked: &BakedEphemeral) {
    if baked.inserted_into_pool
        && let Some(removed) = st.fixed_pool.remove(&baked.pool_key)
    {
        st.cache.unregister_external(&removed.input.value);
        settle(st);
    }
    if baked.inserted_ephemeral {
        st.ephemeral_fixed_blobs.remove(&baked.hash);
        release_ephemeral_blobs(library, &[baked.hash]);
    }
}

/// 一時固定ブロブ（`"png"` / `"cube"`）のバイト列をクラッシュ安全な手順
/// （`announce(Place)` → staging 同期書込 → 原子 rename → `register`＋`clear_pending`）で
/// CAS＋`blobs` 台帳へ登録する。戻り値 `(hash, blob_id, created_new_blob)`。
pub(in crate::edit::editor) fn place_ephemeral_bytes(
    library: &Library,
    ext: &str,
    bytes: &[u8],
) -> Result<(Digest, i64, bool), EditorError> {
    let hash_arr = *blake3::hash(bytes).as_bytes();
    let hash = Digest(hash_arr);
    let size = bytes.len() as u64;
    let db = library.db();
    let layout = library.layout();
    let _gate = library.ingest_exclusive();

    // 既に同じ内容が台帳にあればそのまま再利用（実ファイル欠落時だけ補う）
    if let Some((blob_id, existing_ext, _)) = db.read(|c| ledger::blob_of(c, &hash_arr))? {
        let final_path = layout.content_path(&hash_arr, &existing_ext);
        if !final_path.exists() {
            stage_and_place(layout, &hash_arr, &existing_ext, bytes)?;
        }
        return Ok((hash, blob_id, false));
    }

    let ext_owned = ext.to_string();
    let pending_id = db.write(move |tx| {
        ledger::announce(
            tx,
            &hash_arr,
            &ext_owned,
            ledger::PendingKind::Place,
            None,
            now_ms(),
        )
    })?;

    if let Err(err) = stage_and_place(layout, &hash_arr, ext, bytes) {
        let _ = std::fs::remove_file(layout.content_path(&hash_arr, ext));
        let _ = db.write(move |tx| ledger::clear_pending(tx, &[pending_id]).map(|_| ()));
        return Err(err);
    }

    let ext_owned = ext.to_string();
    let registered = db.write(move |tx| {
        let id = ledger::register(tx, &hash_arr, &ext_owned, size, now_ms())?;
        ledger::clear_pending(tx, &[pending_id])?;
        Ok(id)
    });
    match registered {
        Ok(blob_id) => Ok((hash, blob_id, true)),
        Err(err) => {
            // 台帳登録に失敗した場合、台帳に未登録なら置いたファイルを消して予告を消す
            let listed = db
                .read(|c| ledger::id_of(c, &hash_arr))
                .ok()
                .flatten()
                .is_some();
            if !listed {
                let _ = std::fs::remove_file(layout.content_path(&hash_arr, ext));
            }
            let _ = db.write(move |tx| ledger::clear_pending(tx, &[pending_id]).map(|_| ()));
            Err(err.into())
        }
    }
}

fn stage_and_place(
    layout: &crate::library::Layout,
    hash: &[u8; 32],
    ext: &str,
    bytes: &[u8],
) -> Result<(), EditorError> {
    std::fs::create_dir_all(layout.staging_dir()).map_err(crate::CoreError::from)?;
    let part = layout.staging_dir().join(format!(
        "ephemeral-{}-{}.{ext}.part",
        hex(&hash[..8]),
        std::process::id()
    ));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = File::create(&part)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&part);
        return Err(crate::CoreError::from(err).into());
    }
    let staged = Staged {
        path: part.clone(),
        hash: *hash,
        size: bytes.len() as u64,
    };
    let final_path = layout.content_path(hash, ext);
    if let Err(err) = place(&staged, &final_path) {
        let _ = std::fs::remove_file(&part);
        return Err(err.into());
    }
    Ok(())
}

/// [`ensure_head_ephemeral_blobs_in_db`] の結果。
pub(in crate::edit::editor) struct EnsureEphemeralResult {
    /// 今回の呼び出しで新規に DB 台帳・CAS へ再登録したブロブ一覧（呼び出し元失敗時のロールバック用）。
    pub(in crate::edit::editor) restored: Vec<Digest>,
    /// `st.session.head()` の `Fixed` スロットの中に DB 台帳に存在しない外部素材（再生成不能）が含まれるか。
    pub(in crate::edit::editor) missing_in_db: bool,
}

/// 現在の確定頭（`st.session.head()`）が参照する一時固定ブロブが、Undo→下書き破棄・下書き再開後の削除→Undo・
/// 別名保存後の片付け等で DB から解放されていた場合、`fixed_pool` の値から `png-kura-enc/1` で決定的に再登録する
/// （Redo→保存／下書きの透過保護）。
///
/// - `ephemeral_only == true`（`Editor::run` / `add_fixed_input`）：`st.ephemeral_fixed_blobs` 追跡対象だけを
///   再登録する。下書き再開時の推定（`created_in_session == false`）で外部作成 PNG だったことが判明した場合は
///   追跡から外して警告のみ出し、対話編集を止めない（`missing_in_db = true`）。
/// - `ephemeral_only == false`（`editor::save`）：`st.session.head()` の全 `Fixed` を検査し、`png-kura-enc/1` で
///   1 ビット同一 BLAKE3 ハッシュに再生成できる一時ブロブのみ再登録する。外部 PNG 等でハッシュが一致しない場合は
///   S29 契約どおり `EditorError::NotFound` を返す（`created_in_session == true` の不一致のみ `Failed`）。
pub(in crate::edit::editor) fn ensure_head_ephemeral_blobs_in_db(
    library: &Library,
    codecs: &CodecSet,
    st: &mut State,
    ephemeral_only: bool,
) -> Result<EnsureEphemeralResult, EditorError> {
    let mut seen = BTreeSet::new();
    let mut needed: Vec<(Digest, [u8; 32])> = Vec::new();
    for slot in st.session.head().inputs() {
        if let DocRole::Fixed { hash } = slot.role
            && seen.insert(hash)
        {
            let opt_digest = anchors::options_digest(&slot.decode)?;
            needed.push((hash, opt_digest));
        }
    }
    if needed.is_empty() {
        return Ok(EnsureEphemeralResult {
            restored: Vec::new(),
            missing_in_db: false,
        });
    }

    let mut restored: Vec<Digest> = Vec::new();
    let mut missing_in_db = false;
    let res: Result<(), EditorError> = (|| {
        for (hash, opt_digest) in needed {
            let exists = library.db().read(|c| ledger::id_of(c, &hash.0))?.is_some();
            if exists {
                continue;
            }
            let origin = st.ephemeral_fixed_blobs.get(&hash).copied();
            let created_in_session = origin.is_some_and(|o| o.created_in_session);
            if ephemeral_only && origin.is_none() {
                // 追跡外の通常固定素材（元アイテムがゴミ箱から空にされた S29 契約やテストダミー入力）は
                // 対話中に勝手な再登録・エラー化をせず、下書き書込だけ抑止する
                missing_in_db = true;
                continue;
            }
            let Some(loaded) = st.fixed_pool.get(&(hash, opt_digest)) else {
                if ephemeral_only && !created_in_session {
                    st.ephemeral_fixed_blobs.remove(&hash);
                    missing_in_db = true;
                    continue;
                }
                return Err(EditorError::NotFound(format!(
                    "固定の素材（{}）がライブラリに見つかりません",
                    hex(&hash.0)
                )));
            };
            let bytes = match loaded.format {
                "png" => {
                    codecs
                        .encode_bytes(&loaded.input.value, "png", &json!({}), &NoMonitor)
                        .map_err(|e| {
                            EditorError::from_engine("一時固定の素材を再エンコードできません", e)
                        })?
                        .0
                }
                "cube" => match &loaded.input.value {
                    Value::Lut(lut) => lut.raw_bytes().to_vec(),
                    _ => {
                        return Err(EditorError::Failed("一時固定の 3D LUT 値が不正です".into()));
                    }
                },
                _ => {
                    if ephemeral_only && !created_in_session {
                        st.ephemeral_fixed_blobs.remove(&hash);
                        missing_in_db = true;
                        continue;
                    }
                    return Err(EditorError::NotFound(format!(
                        "固定の素材（{}）がライブラリに見つかりません",
                        hex(&hash.0)
                    )));
                }
            };
            // CAS・台帳へ配置する前に BLAKE3 ハッシュを照合し、不一致バイト列の混入を防ぐ
            let re_hash = Digest(*blake3::hash(&bytes).as_bytes());
            if re_hash != hash {
                if created_in_session {
                    return Err(EditorError::Failed(format!(
                        "一時固定の素材の再生成ハッシュが一致しません（期待 {}、実測 {}）",
                        hex(&hash.0),
                        hex(&re_hash.0)
                    )));
                }
                if ephemeral_only {
                    // 下書き再開時に `is_draft_only_blob` で推定した PNG / `.cube` が外部作成の通常素材だった場合：
                    // 追跡から除外して警告のみ出し、対話中の Undo・後続編集を継続可能にする
                    st.ephemeral_fixed_blobs.remove(&hash);
                    tracing::warn!(
                        hash = %hex(&hash.0),
                        format = loaded.format,
                        "下書き専有の固定素材は外部作成のため DB へ再登録せず対話表示のみ継続します"
                    );
                    missing_in_db = true;
                    continue;
                }
                // `save()` 時は S29 契約どおり `NotFound` を返す
                return Err(EditorError::NotFound(format!(
                    "固定の素材（{}）がライブラリに見つかりません",
                    hex(&hash.0)
                )));
            }
            let (_, _, created) = place_ephemeral_bytes(library, loaded.format, &bytes)?;
            if created {
                restored.push(hash);
            }
        }
        Ok(())
    })();
    if let Err(err) = res {
        // 途中失敗時は今回の呼び出しで新規登録したブロブをロールバックし、`unreferenced == 0` を維持する
        release_ephemeral_blobs(library, &restored);
        return Err(err);
    }
    Ok(EnsureEphemeralResult {
        restored,
        missing_in_db,
    })
}

/// `st.ephemeral_fixed_blobs` のうち現在の確定頭（`st.session.head()`）に含まれないブロブ
/// （または `include_head == true` のレシピ見本モード時は全一時ブロブ）について、メモリ上の `fixed_pool` と
/// `ephemeral_fixed_blobs` 追跡は Redo 用に残したまま、DB 台帳・CAS の未参照行だけを即座に解放する。
pub(in crate::edit::editor) fn release_unreferenced_ephemeral_blobs(
    library: &Library,
    st: &State,
    include_head: bool,
) {
    if st.ephemeral_fixed_blobs.is_empty() {
        return;
    }
    let targets: Vec<Digest> = if include_head {
        st.ephemeral_fixed_blobs.keys().copied().collect()
    } else {
        let head_hashes: BTreeSet<Digest> = st
            .session
            .head()
            .inputs()
            .iter()
            .filter_map(|s| match s.role {
                DocRole::Fixed { hash } => Some(hash),
                _ => None,
            })
            .collect();
        st.ephemeral_fixed_blobs
            .keys()
            .filter(|h| !head_hashes.contains(*h))
            .copied()
            .collect()
    };
    release_ephemeral_blobs(library, &targets);
}

/// セッション履歴全体（Undo・ヘッド・Redo・仮の値）のどこからも参照されなくなった一時固定ブロブを
/// `fixed_pool`・キャッシュ・`blobs` 台帳・CAS から即座に解放する（Undo→別編集の Redo ブランチの切り捨て対応）。
pub(in crate::edit::editor) fn reap_stale_ephemeral_blobs(library: &Library, st: &mut State) {
    if st.ephemeral_fixed_blobs.is_empty() {
        return;
    }
    let live: BTreeSet<Digest> = st
        .session
        .referenced_inputs()
        .into_iter()
        .filter_map(|s| match s.role {
            DocRole::Fixed { hash } => Some(hash),
            _ => None,
        })
        .collect();
    let stale: Vec<Digest> = st
        .ephemeral_fixed_blobs
        .keys()
        .filter(|h| !live.contains(*h))
        .copied()
        .collect();
    if stale.is_empty() {
        return;
    }
    let mut removed_pool = false;
    for h in &stale {
        st.ephemeral_fixed_blobs.remove(h);
        let pool_keys: Vec<(Digest, [u8; 32])> = st
            .fixed_pool
            .keys()
            .filter(|(d, _)| d == h)
            .copied()
            .collect();
        for pk in pool_keys {
            if let Some(loaded) = st.fixed_pool.remove(&pk) {
                st.cache.unregister_external(&loaded.input.value);
                removed_pool = true;
            }
        }
    }
    if removed_pool {
        settle(st);
    }
    release_ephemeral_blobs(library, &stale);
}

/// 指定した一時固定ブロブ群のうち、台帳のどの参照元（`REFERRERS`）からも参照されていない行だけを
/// `ingest_exclusive` のゲートの中で安全に予告・解放・実ファイル削除する（`unreferenced == 0` 厳守）。
pub(in crate::edit::editor) fn release_ephemeral_blobs(library: &Library, hashes: &[Digest]) {
    if hashes.is_empty() {
        return;
    }
    let raw_hashes: Vec<[u8; 32]> = hashes.iter().map(|d| d.0).collect();
    let db = library.db();
    let layout = library.layout();
    let _gate = library.ingest_exclusive();

    let announced: Vec<([u8; 32], i64)> = match db.write({
        let raw_hashes = raw_hashes.clone();
        move |tx| {
            let now = now_ms();
            let mut out = Vec::new();
            for h in &raw_hashes {
                if let Some((_, ext, _)) = ledger::blob_of(tx, h)? {
                    let pid =
                        ledger::announce(tx, h, &ext, ledger::PendingKind::Delete, None, now)?;
                    out.push((*h, pid));
                }
            }
            Ok(out)
        }
    }) {
        Ok(v) => v,
        Err(err) => {
            tracing::warn!(%err, "一時固定ブロブの削除予告に失敗しました");
            return;
        }
    };
    if announced.is_empty() {
        return;
    }
    let targets: Vec<[u8; 32]> = announced.iter().map(|(h, _)| *h).collect();
    let pending_ids: Vec<i64> = announced.iter().map(|(_, p)| *p).collect();
    let pending_clone = pending_ids.clone();
    let released = match db.write(move |tx| ledger::release(tx, &targets)) {
        Ok(r) => r,
        Err(err) => {
            tracing::warn!(%err, "一時固定ブロブの台帳解放に失敗しました");
            let _ = db.write(move |tx| ledger::clear_pending(tx, &pending_clone).map(|_| ()));
            return;
        }
    };
    if ledger::remove_files(layout, &released) == 0
        && let Err(err) = db.write(move |tx| ledger::clear_pending(tx, &pending_ids).map(|_| ()))
    {
        tracing::warn!(%err, "一時固定ブロブの削除予告を消せませんでした");
    }
}
