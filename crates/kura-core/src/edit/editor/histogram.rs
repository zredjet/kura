//! 表示用ヒストグラム・粗いレベル全体描画の共通基盤・［自動］補正ステップ（M19 段 5。docs/editing.md §19.3）。
//!
//! - [`coarse_level_for_long_edge`]：長辺が指定画素（表示用ヒストグラムは 512 px、段 7 の傾き提案は 1,024 px）を
//!   下回らない最も粗いプレビューレベルを選ぶ（`Indexed8`・フレームの列・音声・大きさ未確定は 0）。
//! - [`render_coarse_whole`]：ビューポートに切り抜かれていない出力全体（または任意ノードの入力 0 全体）を
//!   粗いレベルで `render_area` により描画する共通ヘルパ。`admit_preview` は必ずプールの外で確保し、
//!   すべての `Downscale` 継ぎ目ノードの `cache.last` を Drop ガードで保護してキャンバスの差分再縮小との干渉を防ぐ。
//! - [`auto_adjust_step`]：`Step::AutoAdjust { node }` の実体。対象ノードの入力 0 を等倍で解析（キャッシュ優先・
//!   ミス時のみ上流だけへ切り詰めた前段計画を `render_area(Area::All)` で描画して `PartialValue::exact()` を経由し、
//!   `cache.last`・`focus` ピンを壊さない）し、`adjust.levels` / `adjust.white_balance` の引数を通常の
//!   `Edit::SetParams`（取り消し 1 操作）で書き込む。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use kura_engine::analysis::image::histogram::{
    Histogram, HistogramOutput, count_partial, count_raster,
};
use kura_engine::analysis::{Analysis, NoParams};
use kura_engine::doc::{InputId, NodeId, PortRef};
use kura_engine::ops::adjust::auto_levels::auto_levels_params;
use kura_engine::ops::adjust::auto_white_balance::auto_white_balance_params;
use kura_engine::ops::adjust::white_balance::WhiteBalanceParams;
use kura_engine::render::area::AreaRequest;
use kura_engine::render::cache::{
    Fingerprint, FingerprintedInput, NodeCache, SavedLast, analysis_fingerprint,
};
use kura_engine::render::estimate::{EstimateSpec, Source};
use kura_engine::render::preview::{LevelPlan, MAX_LEVEL, level_size};
use kura_engine::render::region::{Area, PartialValue};
use kura_engine::session::{CommitMode, Edit};
use kura_engine::value::PixelFormat;
use kura_engine::{Dim, EngineError, Monitor, Plan, Shape, Value};

use super::{
    Editor, EditorEnv, EditorError, ProblemCode, State, commit_doc_checked, editor_of, settle,
};

/// 表示用ヒストグラムで要求する最小長辺（docs/editing.md §19.3）。
pub const HISTOGRAM_MIN_LONG_EDGE: u32 = 512;

/// 表示用ヒストグラムのキャッシュ上限（出力指紋 × レベル × フレーム。出力とノード入力が共存できるよう 16 件）。
pub(super) const HISTOGRAM_LRU: usize = 16;

/// `image.histogram` のキャッシュ見積もりバイト数（`Histogram::estimate` と合わせる）。
const HISTOGRAM_CACHE_BYTES: u64 = 24_576;

/// 表示用ヒストグラムおよび粗いレベル全体描画の対象（M19 段 5・段 7）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistogramTarget {
    /// 文書の出力全体。
    Output,
    /// 指定ノードの入力 0 の全体。
    NodeInput(NodeId),
}

pub(super) type CoarseTarget = HistogramTarget;

/// 表示用ヒストグラムの応答。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayHistogram {
    /// 計算したときの文書の rev（フロントは古い rev の応答を破棄する）。
    pub rev: u64,
    /// 数えたフレーム（1 枚の画像は 0）。
    pub frame: u32,
    /// 対象ノード（出力全体なら None、ノード入力なら Some(node_id)）。
    pub node: Option<NodeId>,
    pub r: [u64; 256],
    pub g: [u64; 256],
    pub b: [u64; 256],
    pub y: [u64; 256],
    /// 数えた画素の総数（アルファ 0 を除く）。
    pub count: u64,
}

impl DisplayHistogram {
    fn from_output(rev: u64, frame: u32, node: Option<NodeId>, out: &HistogramOutput) -> Self {
        Self {
            rev,
            frame,
            node,
            r: out.r,
            g: out.g,
            b: out.b,
            y: out.y,
            count: out.count,
        }
    }
}

/// 粗いレベル描画・比較描画ですべての `Downscale` 継ぎ目ノードの `cache.last` を必ず元の状態へ戻す Drop ガード（M20 段 3）。
/// キャッシュに既に記録されている継ぎ目と、今回の計画が含む継ぎ目の和集合を退避し、
/// もとが無かった（`None`）継ぎ目も Drop 時に取り除いてキャンバスの差分再縮小との干渉を防ぐ。
pub(super) struct SeamLastGuard<'a> {
    pub(super) cache: &'a mut NodeCache,
    saved: Vec<(NodeId, Option<SavedLast>)>,
}

impl<'a> SeamLastGuard<'a> {
    pub(super) fn new(cache: &'a mut NodeCache, plan_seams: &[NodeId]) -> Self {
        let mut ids: BTreeSet<NodeId> = cache.seam_last_ids().into_iter().collect();
        ids.extend(plan_seams.iter().copied());
        let saved = ids
            .into_iter()
            .map(|id| {
                let prev = cache.take_last(id);
                (id, prev)
            })
            .collect();
        Self { cache, saved }
    }
}

impl Drop for SeamLastGuard<'_> {
    fn drop(&mut self) {
        for (id, prev) in self.saved.drain(..) {
            match prev {
                Some(saved) => self.cache.restore_last(id, saved),
                None => {
                    let _ = self.cache.take_last(id);
                }
            }
        }
    }
}

/// 長辺が `min_long_edge` px・短辺が `min_short_edge` px を下回らない最も粗いプレビューレベル（0..=`MAX_LEVEL`）。
/// `Indexed8`・フレームの列・音声・大きさ未確定の形はレベル 0。
pub(super) fn coarse_level_for_edges(full: &Shape, min_long_edge: u32, min_short_edge: u32) -> u8 {
    let Shape::Image {
        w: Dim::Exact(w),
        h: Dim::Exact(h),
        fmt,
    } = *full
    else {
        return 0;
    };
    if fmt == PixelFormat::Indexed8 {
        return 0;
    }
    let min_long = u64::from(min_long_edge);
    let min_short = u64::from(min_short_edge);
    for k in (1..=MAX_LEVEL).rev() {
        let lw = level_size(w, k);
        let lh = level_size(h, k);
        if lw.max(lh) >= min_long && lw.min(lh) >= min_short {
            return k;
        }
    }
    0
}

/// 長辺が `min_long_edge` px を下回らない最も粗いプレビューレベル（0..=`MAX_LEVEL`）。
/// `Indexed8`・フレームの列・音声・大きさ未確定の形はレベル 0（`choose_level` の両軸判定と異なり、横長・縦長でも長辺で選ぶ）。
pub fn coarse_level_for_long_edge(full: &Shape, min_long_edge: u32) -> u8 {
    coarse_level_for_edges(full, min_long_edge, 1)
}

/// ポート `port` から到達可能な上流ノードと到達可能な入力（主入力は種共有のため常に残す）だけに切り詰めた
/// 前段計画をコンパイルする（等倍。M20 段 3 の複数入力・分岐 DAG 対応）。
/// 下流ノードや未到達の固定素材を残すと `EstimateSpec` が余計な操作・入力を合算するため必ず絞る。
pub(super) fn compile_port_plan(
    editor: &Editor,
    st: &State,
    snap: &kura_engine::session::Snapshot,
    port: PortRef,
) -> Result<Plan, EngineError> {
    let mut g = snap.to_graph();
    let mut keep = BTreeSet::new();
    let mut keep_inputs = BTreeSet::new();
    let mut stack = Vec::new();
    match port {
        PortRef::Node { id } => stack.push(id),
        PortRef::Input { id } => {
            keep_inputs.insert(id);
        }
    }
    while let Some(id) = stack.pop() {
        if !keep.insert(id) {
            continue;
        }
        if let Some(n) = g.nodes.iter().find(|n| n.id == id) {
            for inp in &n.inputs {
                match *inp {
                    PortRef::Node { id: prev } => stack.push(prev),
                    PortRef::Input { id: in_id } => {
                        keep_inputs.insert(in_id);
                    }
                }
            }
        }
    }
    g.nodes.retain(|n| keep.contains(&n.id));
    g.inputs = kura_engine::doc::retain_used_inputs(&g.inputs, &keep_inputs);
    g.outputs.retain(|o| o.id == st.output);
    let Some(out) = g.outputs.iter_mut().find(|o| o.id == st.output) else {
        return Err(EngineError::Internal("文書に出力がありません".into()));
    };
    out.from = port;
    out.quantize = None;
    let snap_shapes = st.shapes_for(snap);
    let shapes: BTreeMap<InputId, Shape> = g
        .inputs
        .iter()
        .filter_map(|slot| snap_shapes.get(&slot.id).map(|sh| (slot.id, *sh)))
        .collect();
    editor
        .runtime
        .preview(|e| e.compile(&g, &shapes))
        .map_err(EngineError::Invalid)
}

/// 計画 `plan` が持つ入力スロット ID だけに `inputs` を射影する（部分計画の複数入力整合。M20 段 3）。
pub(super) fn plan_inputs(
    plan: &Plan,
    inputs: &BTreeMap<InputId, FingerprintedInput>,
) -> BTreeMap<InputId, FingerprintedInput> {
    let mut out = BTreeMap::new();
    for id in plan.input_ids() {
        if let Some(v) = inputs.get(&id) {
            out.insert(id, v.clone());
        }
    }
    out
}

/// ポートの指紋を引く（作業色空間を反映した実効入力指紋を含む）。
fn port_fingerprint(
    fps: &kura_engine::render::cache::Fingerprints,
    port: PortRef,
) -> Option<Fingerprint> {
    fps.port(port)
}

/// ポートの形を引く。
pub(super) fn port_shape(
    plan: &Plan,
    shapes: &std::collections::BTreeMap<kura_engine::doc::InputId, Shape>,
    port: PortRef,
) -> Option<Shape> {
    match port {
        PortRef::Input { id } => shapes.get(&id).copied(),
        PortRef::Node { id } => plan.node_shape(id),
    }
}

/// 予算確保の失敗を `TooLarge` / `Busy` へ判別して `EditorError` へ変換する。
pub(super) fn admit_err(
    editor: &Editor,
    plan: &Plan,
    spec: EstimateSpec<'_>,
    st: &mut State,
    e: EngineError,
) -> EditorError {
    let problem = editor.admit_problem(plan, spec, st, e);
    settle(st);
    match problem.code {
        ProblemCode::TooLarge => EditorError::TooLarge(problem.message),
        ProblemCode::Busy => EditorError::Busy(problem.message),
        _ => EditorError::Failed(problem.message),
    }
}

/// 粗いレベルの計画と出力指紋・対象範囲（1 回だけ計算してキャッシュ参照と描画で共有する）。
struct CoarsePlan {
    lp: LevelPlan,
    out_fp: Fingerprint,
    area: Area,
    effective_frame: u32,
}

fn prepare_coarse(
    editor: &Editor,
    st: &State,
    target: CoarseTarget,
    min_long_edge: u32,
    min_short_edge: u32,
    frame: u32,
) -> Result<CoarsePlan, EditorError> {
    if st.plan_rev != st.session.rev() {
        return Err(EditorError::Invalid {
            message: "今の文書の計画を作れません".into(),
            issues: Vec::new(),
        });
    }
    let base_plan = match target {
        CoarseTarget::Output => st.plan.clone(),
        CoarseTarget::NodeInput(node_id) => {
            let port = st
                .plan
                .node_inputs(node_id)
                .and_then(|ins| ins.first().copied())
                .ok_or_else(|| {
                    EditorError::NotFound(format!("ノード {} がありません", node_id.0))
                })?;
            compile_port_plan(editor, st, st.session.current(), port)
                .map_err(|e| EditorError::from_engine("前段の計画を作れません", e))?
        }
    };
    let full = base_plan
        .output_shapes()
        .into_iter()
        .find(|(id, _)| *id == st.output)
        .map(|(_, s)| s)
        .ok_or_else(|| EditorError::Failed("文書に出力がありません".into()))?;
    let effective_frame = match full {
        Shape::Image { .. } => {
            if matches!(target, CoarseTarget::Output) && frame != 0 {
                return Err(EditorError::Invalid {
                    message: format!("1 枚の画像にフレーム {frame} は指定できません"),
                    issues: Vec::new(),
                });
            }
            0
        }
        Shape::Frames { count, .. } => {
            let max = count.max();
            if matches!(target, CoarseTarget::Output) {
                if u64::from(frame) >= max {
                    return Err(EditorError::Invalid {
                        message: format!("フレーム {frame} は範囲の外です"),
                        issues: Vec::new(),
                    });
                }
                frame
            } else {
                u32::try_from(u64::from(frame).min(max.saturating_sub(1))).unwrap_or(0)
            }
        }
        Shape::Audio { .. } | Shape::Font { .. } | Shape::Lut { .. } => {
            return Err(EditorError::Invalid {
                message: "画像以外には使えません".into(),
                issues: Vec::new(),
            });
        }
    };
    let want = coarse_level_for_edges(&full, min_long_edge, min_short_edge);
    let lp = editor
        .runtime
        .preview(|e| e.plan_level(&base_plan, want))
        .map_err(|e| EditorError::from_engine("粗いレベルの計画を作れません", e))?;
    let lp_inputs = plan_inputs(&lp.plan, &st.inputs);
    let fps = editor
        .runtime
        .preview(|e| e.fingerprints(&lp.plan, &lp_inputs))
        .map_err(|e| EditorError::from_engine("指紋を求められません", e))?;
    let out_fp = fps
        .outputs
        .iter()
        .find(|(id, _)| *id == st.output)
        .map(|(_, fp)| *fp)
        .ok_or_else(|| EditorError::Failed("出力の指紋がありません".into()))?;
    let area = match full {
        Shape::Frames { .. } => Area::whole_frame(effective_frame),
        _ => Area::All,
    };
    Ok(CoarsePlan {
        lp,
        out_fp,
        area,
        effective_frame,
    })
}

fn render_prepared_coarse(
    editor: &Editor,
    st: &mut State,
    target: CoarseTarget,
    prepared: &CoarsePlan,
    mon: &dyn Monitor,
) -> Result<PartialValue, EditorError> {
    let level = prepared.lp.plan.level();
    // すでに同じ rev・同じレベルの公開済み表示が対象フレーム全体を覆っていれば再描画せず再利用する
    if matches!(target, CoarseTarget::Output)
        && let Some(pv) = editor.published_value(st.session.rev().0, level)
        && pv.covers(&prepared.area)
    {
        return Ok(pv);
    }
    let lp_inputs = plan_inputs(&prepared.lp.plan, &st.inputs);
    let spec = EstimateSpec::new(0).all_inputs(&prepared.lp.plan, Source::Held);
    if let Err(e) = editor.runtime.admit_preview(
        &prepared.lp.plan,
        spec.clone(),
        &lp_inputs,
        &mut st.cache,
        &mut st.lease,
    ) {
        return Err(admit_err(editor, &prepared.lp.plan, spec, st, e));
    }
    let req = AreaRequest {
        output: st.output,
        area: prepared.area.clone(),
    };
    let seams = prepared.lp.plan.seam_node_ids();
    let rendered = {
        let guard = SeamLastGuard::new(&mut st.cache, &seams);
        editor
            .runtime
            .preview(|e| e.render_area(&prepared.lp.plan, &lp_inputs, guard.cache, &req, None, mon))
    };
    settle(st);
    let ar = rendered.map_err(|e| EditorError::from_engine("粗いレベルを描けません", e))?;
    Ok(ar.value)
}

/// 出力全体（またはノードの入力 0 全体）を、長辺が `min_long_edge` px・短辺が `min_short_edge` px 以上になる
/// 最も粗いレベルで描く共通ヘルパ（`(値, レベル, 出力指紋, 実際に描いたフレーム番号)`）。
/// 必ずプールの外から呼び、`admit_preview` をプール外で行う。
pub(super) fn render_coarse_whole_min_short(
    editor: &Editor,
    st: &mut State,
    target: CoarseTarget,
    min_long_edge: u32,
    min_short_edge: u32,
    frame: u32,
    mon: &dyn Monitor,
) -> Result<(PartialValue, u8, Fingerprint, u32), EditorError> {
    let prepared = prepare_coarse(editor, st, target, min_long_edge, min_short_edge, frame)?;
    let pv = render_prepared_coarse(editor, st, target, &prepared, mon)?;
    Ok((
        pv,
        prepared.lp.plan.level(),
        prepared.out_fp,
        prepared.effective_frame,
    ))
}

/// 出力全体（またはノードの入力 0 全体）を、長辺が `min_long_edge` px 以上になる最も粗いレベルで描く共通ヘルパ。
/// 必ずプールの外から呼び、`admit_preview` をプール外で行う。
#[cfg(test)]
pub(super) fn render_coarse_whole(
    editor: &Editor,
    st: &mut State,
    target: CoarseTarget,
    min_long_edge: u32,
    frame: u32,
    mon: &dyn Monitor,
) -> Result<(PartialValue, u8, Fingerprint, u32), EditorError> {
    render_coarse_whole_min_short(editor, st, target, min_long_edge, 1, frame, mon)
}

/// 表示用ヒストグラム（文書の出力全体）。[`histogram_target`] の省略形。
pub fn histogram(
    env: &EditorEnv<'_>,
    session: &str,
    frame: u32,
) -> Result<Option<DisplayHistogram>, EditorError> {
    histogram_target(env, session, frame, HistogramTarget::Output)
}

/// 表示用ヒストグラム（`edit_histogram` の実体）：出力全体または指定ノードの入力 0 全体を長辺 ≥ 512 px の最も粗いレベルで描いて数える。
/// `Latest` を supersede せず（キャンバス描画を止めない）、新しい `edit_step`/`edit_view` が来たら自ら中断して `Ok(None)` を返す。
pub fn histogram_target(
    env: &EditorEnv<'_>,
    session: &str,
    frame: u32,
    target: HistogramTarget,
) -> Result<Option<DisplayHistogram>, EditorError> {
    let editor = editor_of(env, session)?;
    // supersede せずに世代だけ取る：進行中の表示は止めず、後から新しい要求が来たらこの計算がすぐ止まる
    let ticket = editor.latest.issue(editor.cancel.clone());
    let mut guard = editor.lock_state();
    let st = guard.as_mut().ok_or(EditorError::NoSession)?;
    histogram_with_monitor(&editor, st, frame, target, &ticket)
}

pub(super) fn histogram_with_monitor(
    editor: &Editor,
    st: &mut State,
    frame: u32,
    target: HistogramTarget,
    mon: &dyn Monitor,
) -> Result<Option<DisplayHistogram>, EditorError> {
    if mon.canceled() {
        return if editor.cancel.canceled() {
            Err(EditorError::Canceled)
        } else {
            Ok(None)
        };
    }
    let rev = st.session.rev().0;
    let node = match target {
        HistogramTarget::Output => None,
        HistogramTarget::NodeInput(id) => Some(id),
    };
    let prepared = prepare_coarse(editor, st, target, HISTOGRAM_MIN_LONG_EDGE, 1, frame)?;
    let level = prepared.lp.plan.level();
    let ef = prepared.effective_frame;
    let key = (prepared.out_fp, level, ef);
    // LRU キャッシュヒット（同じ対象ポート指紋・レベル・フレームなら 0 ms で返し、最近使ったフラグとして末尾へ移す）
    if let Some(pos) = st.histograms.iter().position(|(k, _)| *k == key) {
        let entry = st.histograms.remove(pos);
        let res = DisplayHistogram::from_output(rev, ef, node, &entry.1);
        st.histograms.push(entry);
        return Ok(Some(res));
    }
    let pv = match render_prepared_coarse(editor, st, target, &prepared, mon) {
        Ok(v) => v,
        Err(EditorError::Canceled) => {
            return if editor.cancel.canceled() {
                Err(EditorError::Canceled)
            } else {
                Ok(None)
            };
        }
        Err(e) => return Err(e),
    };
    let out = match editor.runtime.preview(|_| count_partial(&pv, ef, mon)) {
        Ok(out) => out,
        Err(e) if matches!(e.root(), EngineError::Canceled) => {
            return if editor.cancel.canceled() {
                Err(EditorError::Canceled)
            } else {
                Ok(None)
            };
        }
        Err(e) => return Err(EditorError::from_engine("ヒストグラムを数えられません", e)),
    };
    st.histograms.retain(|(k, _)| *k != key);
    st.histograms.push((key, out.clone()));
    while st.histograms.len() > HISTOGRAM_LRU {
        st.histograms.remove(0);
    }
    Ok(Some(DisplayHistogram::from_output(rev, ef, node, &out)))
}

/// `Step::AutoAdjust { node }` の実体（プール外から呼ぶ）：
/// 1. 対象ノードが `adjust.levels` / `adjust.white_balance` かつ入力 0 が 1 枚の画像であることを確認する。
///    グレー入力の `adjust.white_balance` は等倍ヒストグラムを取らずに恒等 `(0.0, 0.0)` へ短絡する。
/// 2. 入力 0 の等倍指紋で解析キャッシュ（`image.histogram` v1）を引き、ミスなら直接入力／キャッシュ値／上流だけへ
///    切り詰めた前段計画の `render_area(Area::All)`（`admit_preview` はプール外、結果は `PartialValue::exact()` の
///    型バリアを通して `count_raster` で集計）で等倍解析してキャッシュへ登録する。
/// 3. 純粋関数で求めた引数を通常の `Edit::SetParams`（取り消し 1 操作）で確定する。
pub(super) fn auto_adjust_step(
    editor: &Editor,
    st: &mut State,
    node: NodeId,
    mon: &dyn Monitor,
) -> Result<Option<NodeId>, EditorError> {
    let head = st.session.head().clone();
    let op_id = head
        .nodes()
        .find(|n| n.id == node)
        .map(|n| n.op.to_string())
        .ok_or_else(|| {
            EditorError::from_engine(
                "編集操作を適用できません",
                EngineError::Invalid(kura_engine::Issues::one(kura_engine::Issue::error(
                    kura_engine::IssueCode::BadInput,
                    format!("ノード {} がありません", node.0),
                ))),
            )
        })?;
    if op_id != "adjust.levels" && op_id != "adjust.white_balance" {
        return Err(EditorError::from_engine(
            "編集操作を適用できません",
            EngineError::Unsupported(format!("{op_id} は［自動］補正に対応していません")),
        ));
    }
    let head_shapes = st.shapes_for(&head);
    let head_plan = if st.plan_rev == st.session.head_rev() {
        st.plan.clone()
    } else {
        editor
            .runtime
            .preview(|e| e.compile_snapshot(&head, &head_shapes, Some(&st.plan)))
            .map_err(|e| {
                EditorError::from_engine("編集操作を適用できません", EngineError::Invalid(e))
            })?
    };
    let in_port = head_plan
        .node_inputs(node)
        .and_then(|ins| ins.first().copied())
        .ok_or_else(|| EditorError::Failed("ノードの入力 0 がありません".into()))?;
    let in_shape = port_shape(&head_plan, &head_shapes, in_port)
        .ok_or_else(|| EditorError::Failed("ノードの入力 0 の形がありません".into()))?;
    let Shape::Image { fmt, .. } = in_shape else {
        return Err(EditorError::from_engine(
            "編集操作を適用できません",
            EngineError::Unsupported("［自動］補正は 1 枚の画像にだけ使えます".into()),
        ));
    };

    // グレー入力のホワイトバランスは中立（0.0, 0.0）と決まっているので等倍解析を省く
    if op_id == "adjust.white_balance"
        && matches!(
            fmt,
            PixelFormat::Gray8 | PixelFormat::GrayA8 | PixelFormat::Gray16 | PixelFormat::GrayA16
        )
    {
        let params = serde_json::to_value(WhiteBalanceParams::default())
            .map_err(|e| EditorError::Failed(format!("引数を直列化できません: {e}")))?;
        return editor
            .runtime
            .preview(|e| {
                commit_doc_checked(e, st, Edit::SetParams { node, params }, CommitMode::Step)
            })
            .map(|c| c.created)
            .map_err(|e| EditorError::from_engine("編集操作を適用できません", e));
    }

    let head_inputs = st.plan_inputs(&head_plan);
    let fps = editor
        .runtime
        .preview(|e| e.fingerprints(&head_plan, &head_inputs))
        .map_err(|e| EditorError::from_engine("編集操作を適用できません", e))?;
    let in_fp = port_fingerprint(&fps, in_port)
        .ok_or_else(|| EditorError::Failed("入力 0 の指紋がありません".into()))?;
    let params_json = serde_json::to_value(NoParams {})
        .map_err(|e| EditorError::Failed(format!("引数を直列化できません: {e}")))?;
    let hist_key = analysis_fingerprint(in_fp, Histogram::ID, Histogram::VERSION, &params_json)
        .map_err(|e| EditorError::from_engine("編集操作を適用できません", e))?;

    // 1. 解析キャッシュヒット（0 ms）
    let hist: HistogramOutput = if let Some(cached) = st.cache.peek_analysis(&hist_key) {
        cached
            .downcast_ref::<HistogramOutput>()
            .ok_or_else(|| EditorError::Failed("image.histogram の型が違います".into()))?
            .clone()
    } else {
        // 2. 直接入力か、キャッシュ済みの等倍値があれば描画せずそのまま解析
        //    （作業色空間が有効なときは入力境界変換済みのキャッシュ値を使い、未キャッシュなら前段計画で変換して取る）
        let direct = match in_port {
            PortRef::Input { id } if head_plan.working_color_space().is_none() => {
                head_inputs.get(&id).map(|fi| fi.value.clone())
            }
            PortRef::Input { .. } | PortRef::Node { .. } => st.cache.peek_value(&in_fp),
        };
        let out = if let Some(Value::Image(img)) = direct {
            editor
                .runtime
                .preview(|_| count_raster(&img.px, mon))
                .map_err(|e| EditorError::from_engine("ヒストグラムを数えられません", e))?
        } else {
            // 3. 未キャッシュの上流ノードがある場合：上流だけへ切り詰めた前段計画に対してプール外で予算確保し、
            //    render_area(Area::All) で等倍描画（下流の cache.last・focus ピン・cache.prev を壊さない）
            let prefix_plan = compile_port_plan(editor, st, &head, in_port)
                .map_err(|e| EditorError::from_engine("前段の計画を作れません", e))?;
            let prefix_inputs = plan_inputs(&prefix_plan, &st.inputs);
            let spec = EstimateSpec::new(0).all_inputs(&prefix_plan, Source::Held);
            if let Err(e) = editor.runtime.admit_preview(
                &prefix_plan,
                spec.clone(),
                &prefix_inputs,
                &mut st.cache,
                &mut st.lease,
            ) {
                return Err(admit_err(editor, &prefix_plan, spec, st, e));
            }
            let req = AreaRequest {
                output: st.output,
                area: Area::All,
            };
            let rendered = editor.runtime.preview(|e| {
                e.render_area(&prefix_plan, &prefix_inputs, &mut st.cache, &req, None, mon)
            });
            settle(st);
            let ar = rendered.map_err(|e| EditorError::from_engine("前段を描けません", e))?;
            // §12.3 の型バリア：Origin::Exact の等倍画像だけを解析キャッシュの計算に使う
            let Some(Value::Image(img)) = ar.value.exact() else {
                return Err(EditorError::Failed("等倍の入力画像を取得できません".into()));
            };
            editor
                .runtime
                .preview(|_| count_raster(&img.px, mon))
                .map_err(|e| EditorError::from_engine("ヒストグラムを数えられません", e))?
        };
        st.cache
            .put_analysis(hist_key, Arc::new(out.clone()), HISTOGRAM_CACHE_BYTES);
        out
    };

    let params = if op_id == "adjust.levels" {
        serde_json::to_value(auto_levels_params(&hist, 0.1, false))
            .map_err(|e| EditorError::Failed(format!("引数を直列化できません: {e}")))?
    } else {
        serde_json::to_value(auto_white_balance_params(&hist, 100.0))
            .map_err(|e| EditorError::Failed(format!("引数を直列化できません: {e}")))?
    };
    editor
        .runtime
        .preview(|e| commit_doc_checked(e, st, Edit::SetParams { node, params }, CommitMode::Step))
        .map(|c| c.created)
        .map_err(|e| EditorError::from_engine("編集操作を適用できません", e))
}

#[cfg(test)]
mod tests {
    use kura_engine::shape::Fullness;

    use super::*;

    #[test]
    fn coarse_level_uses_long_edge_not_both_axes() {
        // 24MP (6000×4000) → レベル 3 で 750×500（長辺 750 ≥ 512）
        let photo = Shape::Image {
            w: Dim::Exact(6000),
            h: Dim::Exact(4000),
            fmt: PixelFormat::Rgb8,
        };
        assert_eq!(coarse_level_for_long_edge(&photo, 512), 3);
        assert_eq!(coarse_level_for_long_edge(&photo, 1024), 2);
        // 横長パノラマ (4000×600)：choose_level(512, 512) だと短辺 600 でレベル 0 に落ちるが、長辺判定ではレベル 2 (1000×150)
        let pano = Shape::Image {
            w: Dim::Exact(4000),
            h: Dim::Exact(600),
            fmt: PixelFormat::Rgb8,
        };
        assert_eq!(coarse_level_for_long_edge(&pano, 512), 2);
        // 小さい画像 (800×600)：レベル 1 で 400×300 (< 512) なのでレベル 0
        let small = Shape::Image {
            w: Dim::Exact(800),
            h: Dim::Exact(600),
            fmt: PixelFormat::Rgb8,
        };
        assert_eq!(coarse_level_for_long_edge(&small, 512), 0);
        // Indexed8・Frames・AtMost は常にレベル 0
        let indexed = Shape::Image {
            w: Dim::Exact(4000),
            h: Dim::Exact(4000),
            fmt: PixelFormat::Indexed8,
        };
        assert_eq!(coarse_level_for_long_edge(&indexed, 512), 0);
        let frames = Shape::Frames {
            count: Dim::Exact(4),
            w: Dim::Exact(4000),
            h: Dim::Exact(4000),
            fmt: PixelFormat::Rgba8,
            full: Fullness::Full,
        };
        assert_eq!(coarse_level_for_long_edge(&frames, 512), 0);
        let at_most = Shape::Image {
            w: Dim::AtMost(4000),
            h: Dim::AtMost(4000),
            fmt: PixelFormat::Rgb8,
        };
        assert_eq!(coarse_level_for_long_edge(&at_most, 512), 0);
        // 短辺下限あり：2048×12 は min_short=8 でレベル 1 (1024×6) へ落とさずレベル 0 を維持する
        let narrow = Shape::Image {
            w: Dim::Exact(2048),
            h: Dim::Exact(12),
            fmt: PixelFormat::Rgb8,
        };
        assert_eq!(coarse_level_for_long_edge(&narrow, 1024), 1);
        assert_eq!(coarse_level_for_edges(&narrow, 1024, 8), 0);
    }
}
