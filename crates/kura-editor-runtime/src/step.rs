//! 編集操作の適用・プレビュー描画・スポイト・計画管理（`impl Editor` と関連ヘルパー）。

use std::collections::BTreeMap;
use std::time::Instant;

use kura_engine::doc::{InputId, NodeId};
use kura_engine::monitor::{Monitor, Ticket};
use kura_engine::render::area::SpoitAt;
use kura_engine::render::estimate::{CacheProbe, EstimateSpec, Source};
use kura_engine::render::view::ViewRequest;
use kura_engine::session::{CommitMode, Committed, Edit, Rev, Snapshot};
use kura_engine::{Engine, EngineError, Issues, Plan, Shape};
use serde_json::Value as Json;

use super::view::{
    self, ImageViewInfo, ImageViewport, TILE, changed_tiles, display_color_space_with_working,
    format_name, frames_of, shape_size, unmanaged_color_profile, view_area, view_level,
};
use super::{
    Editor, EditorEnv, EditorError, PLAN_LRU, Problem, ProblemCode, Rejected, Sampled, SaveKind,
    State, Step, StepOutcome, ViewInfo, ViewOutcome, Viewport, audio, drop_ml_pins_outside_lock,
    editor_of, histogram, image_tools, layers, selection, shapes_for_snapshot, sync_ml_pins,
};

impl Editor {
    /// 編集操作を適用して表示する（[`step`] の本体）。
    pub(super) fn run(
        &self,
        env: &EditorEnv<'_>,
        steps: Vec<Step>,
        vp: &Viewport,
    ) -> Result<StepOutcome, EditorError> {
        let ticket = self.latest.issue(self.cancel.clone());
        self.latest.supersede(ticket.generation());
        let (res, evicted_pins) = {
            let mut guard = self.lock_state();
            let st = guard.as_mut().ok_or(EditorError::NoSession)?;
            let res = self.run_locked(env, st, steps, vp, &ticket);
            let evicted = sync_ml_pins(st);
            (res, evicted)
        };
        drop_ml_pins_outside_lock(&self.storage, evicted_pins);
        res
    }

    fn run_locked(
        &self,
        env: &EditorEnv<'_>,
        st: &mut State,
        steps: Vec<Step>,
        vp: &Viewport,
        ticket: &Ticket,
    ) -> Result<StepOutcome, EditorError> {
        let mut notices = Vec::new();
        self.sync_save(env, st, &mut notices);
        if st.needs_reopen && !steps.is_empty() {
            return Err(EditorError::Conflict(
                "バージョンに戻したので、エディタを開き直してください".into(),
            ));
        }
        let head = st.session.head_rev();
        let ivp = vp.image();
        let had_ephemeral = !st.ephemeral_fixed_blobs.is_empty();
        let step_res = self.apply_steps(env, st, steps, &ivp);
        layers::merge::reap_stale_ephemeral_blobs(&env.storage, st);
        let draft_wants_head = !self.autosave.is_off()
            && (st.session.is_dirty() || st.saving.is_some_and(|s| s.kind != SaveKind::Revert));
        let mut ensure_res: Result<(), EditorError> = Ok(());
        let mut head_protected_by_draft = false;
        let immediate_draft =
            had_ephemeral || !st.ephemeral_fixed_blobs.is_empty() || st.had_ml_activity;
        if st.session.head_rev() != head {
            if draft_wants_head {
                match layers::merge::ensure_head_ephemeral_blobs_in_db(
                    &env.storage,
                    &self.codecs,
                    st,
                    true,
                ) {
                    Ok(out) => {
                        if !out.missing_in_db {
                            if immediate_draft {
                                head_protected_by_draft = self.schedule_draft_immediate(st);
                            } else {
                                self.schedule_draft(st);
                                head_protected_by_draft = true;
                            }
                        }
                    }
                    Err(err) => {
                        ensure_res = Err(err);
                    }
                }
            } else if immediate_draft {
                self.schedule_draft_immediate(st);
            } else {
                self.schedule_draft(st);
            }
        } else {
            head_protected_by_draft = draft_wants_head;
        }
        // 早期 `?` を行わず無条件に未参照一時ブロブを解放し、単一バッチ `[MergeDown, Undo]`・
        // レシピ見本モード・下書き未書込／失敗時でも `blobs` に未参照行を残さない（`unreferenced == 0`）。
        layers::merge::release_unreferenced_ephemeral_blobs(
            &env.storage,
            st,
            !head_protected_by_draft,
        );
        let (created, rejected) = step_res?;
        ensure_res?;
        let view = self.render(st, vp, ticket)?;
        let selection = selection::sync_after_step(self, st, &ivp);
        Ok(StepOutcome {
            status: Self::status(st),
            created,
            rejected,
            doc: Self::report_doc(st),
            view,
            notices,
            selection,
        })
    }

    /// 編集操作を順に適用する（拒否した編集操作で止める。それより前の編集操作は残る）。`Step::AutoAdjust`・`Step::WhiteBalancePick`・
    /// `Step::ApplyPreset`・選択適用系はプール外での予算確保・DB 読込が必要なためプール外で制御し、ほかの編集操作はプレビューのプールの中で適用する。
    /// プール外の編集操作には `Latest` の `ticket` ではなく `self.cancel` を渡し、新しい要求による `supersede` で
    /// 手自体が消えることを防ぐ（表示の描画だけ `self.render` で `Superseded` になる）。
    pub(super) fn apply_steps(
        &self,
        env: &EditorEnv<'_>,
        st: &mut State,
        steps: Vec<Step>,
        ivp: &ImageViewport,
    ) -> Result<(Vec<NodeId>, Option<Rejected>), EditorError> {
        let mut created = Vec::new();
        for (index, step) in steps.into_iter().enumerate() {
            let before_head = st.session.head_rev();
            enum TrackKind {
                None,
                DirectUndo,
                DirectRedo,
            }
            let (r, track): (Result<Vec<NodeId>, EditorError>, TrackKind) = match step {
                Step::AutoAdjust { node } => (
                    histogram::auto_adjust_step(self, st, node, self.cancel.as_ref())
                        .map(|opt| opt.into_iter().collect()),
                    TrackKind::None,
                ),
                Step::WhiteBalancePick {
                    node,
                    frame,
                    x,
                    y,
                    in_node_space,
                } => (
                    image_tools::white_balance_pick_step(
                        self,
                        st,
                        node,
                        frame,
                        x,
                        y,
                        in_node_space,
                        self.cancel.as_ref(),
                    ),
                    TrackKind::None,
                ),
                Step::ApplyPreset { recipe_id, at } => (
                    image_tools::apply_preset_step(env, self, st, recipe_id, at),
                    TrackKind::None,
                ),
                Step::ApplySelectionAdjust { op, v, params, at } => (
                    selection::apply_selection_adjust(self, st, op, v, params, at),
                    TrackKind::None,
                ),
                Step::ApplySelectionFill {
                    color,
                    opacity,
                    blend,
                    at,
                } => (
                    selection::apply_selection_fill(self, st, color, opacity, blend, at),
                    TrackKind::None,
                ),
                Step::ApplySelectionErase { opacity, at } => (
                    selection::apply_selection_erase(self, st, opacity, at),
                    TrackKind::None,
                ),
                Step::ApplySelectionCrop => (
                    selection::apply_selection_crop(self, st, self.cancel.as_ref()),
                    TrackKind::None,
                ),
                Step::PaintNodeMask { node, actions } => (
                    selection::paint_node_mask(self, st, node, actions),
                    TrackKind::None,
                ),
                Step::RemoveNodeMask { node } => {
                    (selection::remove_node_mask(self, st, node), TrackKind::None)
                }
                Step::UnifiedUndo => (selection::unified_undo(self, st, ivp), TrackKind::None),
                Step::UnifiedRedo => (selection::unified_redo(self, st, ivp), TrackKind::None),
                Step::Paint { actions, target } => (
                    layers::ops::paint_target(
                        self,
                        st,
                        target,
                        actions,
                        layers::ops::PaintExecMode::Commit,
                    ),
                    TrackKind::None,
                ),
                Step::PaintStream { actions, target } => (
                    layers::ops::paint_target(
                        self,
                        st,
                        target,
                        actions,
                        layers::ops::PaintExecMode::Stream,
                    ),
                    TrackKind::None,
                ),
                Step::AddPixelLayer { target, at, name } => (
                    layers::ops::add_pixel_layer(self, st, target, at, name),
                    TrackKind::None,
                ),
                Step::AddImageLayer {
                    item_id,
                    target,
                    at,
                    name,
                    offset,
                } => (
                    layers::ops::add_image_layer(
                        env,
                        self,
                        st,
                        item_id,
                        target,
                        at,
                        offset.unwrap_or(kura_engine::geom::IPoint { x: 0, y: 0 }),
                        name,
                    ),
                    TrackKind::None,
                ),
                Step::AddAdjustmentLayer {
                    op,
                    v,
                    params,
                    target,
                    at,
                    name,
                    attach_selection,
                } => (
                    layers::ops::add_adjustment_layer(
                        self,
                        st,
                        op,
                        v,
                        params,
                        target,
                        at,
                        name,
                        attach_selection,
                    ),
                    TrackKind::None,
                ),
                Step::AddGroupLayer {
                    target,
                    at,
                    pass_through,
                    name,
                } => (
                    layers::ops::add_group_layer(self, st, target, at, pass_through, name),
                    TrackKind::None,
                ),
                Step::RemoveLayer { layer } => {
                    (layers::ops::remove_layer(self, st, layer), TrackKind::None)
                }
                Step::DuplicateLayer { layer } => (
                    layers::ops::duplicate_layer(self, st, layer),
                    TrackKind::None,
                ),
                Step::MoveLayer { layer, target, at } => (
                    layers::ops::move_layer(self, st, layer, target, at),
                    TrackKind::None,
                ),
                Step::GroupLayers {
                    layers: layer_ids,
                    pass_through,
                    name,
                } => (
                    layers::ops::group_layers(self, st, layer_ids, pass_through, name),
                    TrackKind::None,
                ),
                Step::UngroupLayer { layer } => {
                    (layers::ops::ungroup_layer(self, st, layer), TrackKind::None)
                }
                Step::SetLayerClipped { layer, clipped } => (
                    layers::ops::set_layer_clipped(self, st, layer, clipped),
                    TrackKind::None,
                ),
                Step::SetLayerMeta {
                    layer,
                    name,
                    locked,
                } => (
                    layers::ops::set_layer_meta(self, st, layer, name, locked),
                    TrackKind::None,
                ),
                Step::SetLayerVisible { layer, visible } => (
                    layers::ops::set_layer_visible(self, st, layer, visible),
                    TrackKind::None,
                ),
                Step::SetLayerBlend {
                    layer,
                    mode,
                    opacity,
                    commit_mode,
                } => (
                    layers::ops::set_layer_blend(self, st, layer, mode, opacity, commit_mode),
                    TrackKind::None,
                ),
                Step::AddLayerMask { layer, init } => (
                    layers::ops::add_layer_mask(self, st, layer, init),
                    TrackKind::None,
                ),
                Step::RemoveLayerMask { layer } => (
                    layers::ops::remove_layer_mask(self, st, layer),
                    TrackKind::None,
                ),
                Step::SetLayerTransform {
                    layer,
                    offset,
                    delta,
                    resize,
                    commit_mode,
                } => (
                    layers::ops::set_layer_transform(
                        self,
                        st,
                        layer,
                        offset,
                        delta,
                        resize,
                        commit_mode,
                    ),
                    TrackKind::None,
                ),
                Step::MergeDown { layer } => (
                    layers::merge::merge_down(env, self, st, layer, self.cancel.as_ref()),
                    TrackKind::None,
                ),
                Step::MergeLayers { layers: layer_ids } => (
                    layers::merge::merge_layers(env, self, st, layer_ids, self.cancel.as_ref()),
                    TrackKind::None,
                ),
                Step::FlattenLayers => (
                    layers::merge::flatten_layers(env, self, st, self.cancel.as_ref()),
                    TrackKind::None,
                ),
                Step::SetLayerFreeTransform {
                    target,
                    corners,
                    canvas,
                    outside,
                    filter,
                    commit_mode,
                } => (
                    layers::ops::set_layer_free_transform(
                        self,
                        st,
                        target,
                        corners,
                        canvas,
                        outside,
                        filter,
                        commit_mode,
                    ),
                    TrackKind::None,
                ),
                Step::SetLayerWarp {
                    target,
                    cols,
                    rows,
                    points,
                    canvas,
                    outside,
                    filter,
                    commit_mode,
                } => (
                    layers::ops::set_layer_warp(
                        self,
                        st,
                        target,
                        cols,
                        rows,
                        points,
                        canvas,
                        outside,
                        filter,
                        commit_mode,
                    ),
                    TrackKind::None,
                ),
                Step::ApplyPerspective {
                    mode,
                    vertical,
                    horizontal,
                    aspect,
                    quad,
                    canvas,
                    filter,
                    node,
                    commit_mode,
                } => (
                    layers::ops::apply_perspective(
                        self,
                        st,
                        mode,
                        vertical,
                        horizontal,
                        aspect,
                        quad,
                        canvas,
                        filter,
                        node,
                        commit_mode,
                    ),
                    TrackKind::None,
                ),
                Step::LiquifyStream {
                    target,
                    strokes,
                    filter,
                    edge,
                    stream,
                } => (
                    layers::ops::liquify_target(
                        self,
                        st,
                        target,
                        strokes,
                        filter,
                        edge,
                        if stream {
                            layers::ops::PaintExecMode::Stream
                        } else {
                            layers::ops::PaintExecMode::Commit
                        },
                    ),
                    TrackKind::None,
                ),
                Step::TransformNodeMask {
                    node,
                    corners,
                    filter,
                    commit_mode,
                } => (
                    selection::transform_node_mask(self, st, node, corners, filter, commit_mode),
                    TrackKind::None,
                ),
                Step::WarpNodeMask {
                    node,
                    cols,
                    rows,
                    points,
                    filter,
                    commit_mode,
                } => (
                    selection::warp_node_mask(
                        self,
                        st,
                        node,
                        cols,
                        rows,
                        points,
                        filter,
                        commit_mode,
                    ),
                    TrackKind::None,
                ),
                Step::TransformSelectedPixels {
                    target,
                    corners,
                    filter,
                    commit_mode,
                } => (
                    selection::transform_selected_pixels(
                        self,
                        st,
                        target,
                        corners,
                        filter,
                        commit_mode,
                    ),
                    TrackKind::None,
                ),
                Step::AddTextLayer {
                    font_item_id,
                    fallback_font_item_ids,
                    params,
                    anchor,
                    target,
                    at,
                    name,
                } => (
                    layers::ops::add_text_layer(
                        env,
                        self,
                        st,
                        font_item_id,
                        fallback_font_item_ids,
                        params,
                        anchor,
                        target,
                        at,
                        name,
                    ),
                    TrackKind::None,
                ),
                Step::UpdateTextLayer {
                    layer,
                    params,
                    font_item_ids,
                    commit_mode,
                } => (
                    layers::ops::update_text_layer(
                        env,
                        self,
                        st,
                        layer,
                        params,
                        font_item_ids,
                        commit_mode,
                    ),
                    TrackKind::None,
                ),
                Step::AddShapeLayer {
                    params,
                    anchor,
                    target,
                    at,
                    name,
                } => (
                    layers::ops::add_shape_layer(self, st, params, anchor, target, at, name),
                    TrackKind::None,
                ),
                Step::UpdateShapeLayer {
                    layer,
                    params,
                    anchor_delta,
                    commit_mode,
                } => (
                    layers::ops::update_shape_layer(
                        self,
                        st,
                        layer,
                        params,
                        anchor_delta,
                        commit_mode,
                    ),
                    TrackKind::None,
                ),
                Step::ConvertShapeToPath { layer } => (
                    layers::ops::convert_shape_to_path(self, st, layer),
                    TrackKind::None,
                ),
                Step::SetLayerEffects {
                    layer,
                    params,
                    commit_mode,
                } => (
                    layers::ops::set_layer_effects(self, st, layer, params, commit_mode),
                    TrackKind::None,
                ),
                Step::RemoveLayerEffects { layer } => (
                    layers::ops::remove_layer_effects(self, st, layer),
                    TrackKind::None,
                ),
                Step::WrapMaskedLayerForEffects { layer } => (
                    layers::ops::wrap_masked_layer_for_effects(self, st, layer),
                    TrackKind::None,
                ),
                other => {
                    let kind = match &other {
                        Step::Undo => TrackKind::DirectUndo,
                        Step::Redo => TrackKind::DirectRedo,
                        _ => TrackKind::None,
                    };
                    (
                        self.runtime
                            .preview(|e| apply_one_step(e, st, other))
                            .map(|opt| opt.into_iter().collect())
                            .map_err(|err| {
                                EditorError::from_engine("編集操作を適用できません", err)
                            }),
                        kind,
                    )
                }
            };
            match r {
                Ok(ids) => {
                    match track {
                        TrackKind::None => {}
                        TrackKind::DirectUndo => {
                            selection::on_direct_doc_undo(self, st, before_head, ivp);
                        }
                        TrackKind::DirectRedo => {
                            selection::on_direct_doc_redo(self, st, before_head);
                        }
                    }
                    created.extend(ids);
                }
                Err(EditorError::Canceled) => return Err(EditorError::Canceled),
                Err(err) => {
                    if let Err(issues) = self.runtime.preview(|e| ensure_plan(e, st)) {
                        tracing::warn!(
                            ?issues,
                            "拒否した編集操作のあと、今の文書の計画を作れません"
                        );
                    }
                    return Ok((
                        created,
                        Some(Rejected {
                            index,
                            problem: err.problem(),
                        }),
                    ));
                }
            }
        }
        Ok((created, None))
    }

    /// 今の文書を表示の経路で描く（レベルは Rust が決める）。描けなければ `Failed`、新しい要求に取って代わられたら `Superseded`、
    /// 閉じたら Canceled。
    pub(super) fn render(
        &self,
        st: &mut State,
        vp: &Viewport,
        ticket: &Ticket,
    ) -> Result<ViewOutcome, EditorError> {
        if st.plan_rev != st.session.rev() {
            return Ok(ViewOutcome::Failed(Problem {
                code: ProblemCode::Invalid,
                message: "今の文書の計画を作れません（取り消すか、引数を修正してください）".into(),
                issues: Vec::new(),
            }));
        }
        let started = Instant::now();
        let Some(full) = st
            .plan
            .output_shapes()
            .into_iter()
            .find(|(id, _)| *id == st.output)
            .map(|(_, s)| s)
        else {
            return Ok(ViewOutcome::Failed(Problem {
                code: ProblemCode::Invalid,
                message: "文書に出力がありません".into(),
                issues: Vec::new(),
            }));
        };
        let ivp = vp.image();
        if matches!(full, Shape::Audio { .. }) {
            return self.render_audio(st, vp, ticket, full, started);
        }
        let want = view_level(&full, ivp.scale, ivp.interacting, st.pixel_art);
        let lp = match self.runtime.preview(|e| e.plan_level(&st.plan, want)) {
            Ok(lp) => lp,
            Err(e) => return failed(EditorError::from_engine("レベルの計画を作れません", e)),
        };
        let level = lp.plan.level();
        let area = view_area(&full, &ivp, level);
        let lp_inputs = st.plan_inputs(&lp.plan);
        let spec = EstimateSpec::new(0).all_inputs(&lp.plan, Source::Held);
        if let Err(e) = self.runtime.admit_preview(
            &lp.plan,
            spec.clone(),
            &lp_inputs,
            &mut st.cache,
            &mut st.lease,
        ) {
            let problem = self.admit_problem(&lp.plan, spec, st, e);
            settle(st);
            return Ok(ViewOutcome::Failed(problem));
        }
        let req = ViewRequest {
            output: st.output,
            area,
            focus: ivp.focus,
        };
        let (cache, prev) = (&mut st.cache, st.view.as_ref());
        let r = self
            .runtime
            .preview(|e| e.render_view(&lp.plan, &lp_inputs, cache, &req, prev, ticket));
        settle(st);
        match r {
            Ok(vr) => {
                let rev = st.session.rev().0;
                let value = vr.view.value();
                let icc = value.image_meta().and_then(|m| m.icc.as_deref());
                let icc_slice = icc.map(Vec::as_slice);
                let wcs = st.session.current().working_color_space();
                let limits = self.runtime.preview(|e| e.limits().clone());
                if vr.level() == 0
                    && let Some(r) = value.frame_rect(0)
                {
                    st.remember_resolved_size(st.session.rev(), (u64::from(r.w), u64::from(r.h)));
                }
                let resolved_output_size = st.resolved_size(st.session.rev());
                let info = ImageViewInfo {
                    rev,
                    level: vr.level(),
                    fallback: lp.fallback.as_ref().map(view::fallback_name),
                    full: shape_size(&full),
                    canvas: shape_size(&value.shape()),
                    frames: frames_of(value),
                    format: format_name(value),
                    color_space: display_color_space_with_working(value.format(), icc_slice, wcs),
                    unmanaged_color_profile: unmanaged_color_profile(icc_slice),
                    nodes: image_tools::build_node_infos(&st.plan, st.session.current(), st.output),
                    layers: layers::tree::build_layer_tree(
                        &st.plan,
                        &st.shapes,
                        &st.inputs,
                        &limits,
                        st.session.current(),
                        st.output,
                        Some(layers::tree::MlLayerMetaCtx {
                            runtime: &self.runtime,
                            storage: &self.storage,
                            remembered_generators: &st.ml_remembered_generators,
                            remembered_hash_generators: &st.ml_remembered_hash_generators,
                            meta_cache: &mut st.ml_meta_cache,
                            resolved_output_size,
                        }),
                    ),
                    space_reset: st.plan.has_space_reset(st.output),
                    tile: TILE,
                    changed: changed_tiles(&vr.changed),
                    meta_changed: vr.meta_changed,
                    warnings: vr.warnings.clone(),
                    drawn_nodes: vr.drawn_nodes(),
                    ms: started.elapsed().as_secs_f64() * 1000.0,
                };
                self.publish(rev, info.level, vr.view.clone(), wcs);
                st.view = Some(vr.view);
                st.view_rev = Some(st.session.rev());
                Ok(ViewOutcome::Shown(ViewInfo::Image(Box::new(info))))
            }
            Err(e) if matches!(e.root(), EngineError::Canceled) => {
                if self.cancel.canceled() {
                    Err(EditorError::Canceled)
                } else {
                    Ok(ViewOutcome::Superseded)
                }
            }
            Err(e) => failed(EditorError::from_engine("表示を描けません", e)),
        }
    }

    /// 確保できなかった理由：キャッシュのヒットを引いた見積もりが予算の全体を超えれば TooLarge（やり直しても同じ）、ほかは
    /// Busy（一括が使っている・キャッシュの固定した値で埋まっている）。
    pub(super) fn admit_problem(
        &self,
        plan: &Plan,
        spec: EstimateSpec<'_>,
        st: &State,
        e: EngineError,
    ) -> Problem {
        if !matches!(e.root(), EngineError::Limit(_)) {
            return EditorError::from_engine("メモリを確保できません", e).problem();
        }
        let total = self.runtime.budget().total();
        let spec = spec.tasks(self.runtime.preview_threads() as u64);
        let p_inputs = histogram::plan_inputs(plan, &st.inputs);
        let probe = CacheProbe {
            cache: &st.cache,
            inputs: &p_inputs,
        };
        let peak = self
            .runtime
            .preview(|eng| eng.estimate(plan, &spec, Some(probe)))
            .map(|est| est.peak)
            .unwrap_or(u64::MAX);
        let err = if peak > total {
            EditorError::TooLarge(e.to_string())
        } else {
            EditorError::Busy(e.to_string())
        };
        err.problem()
    }
}

/// 描けなかった結果。
pub(super) fn failed(err: EditorError) -> Result<ViewOutcome, EditorError> {
    match err {
        EditorError::Canceled => Err(err),
        other => Ok(ViewOutcome::Failed(other.problem())),
    }
}

/// 描いたあと：確保をキャッシュの使用量に戻す。
pub(super) fn settle(st: &mut State) {
    if let Err(err) = st.lease.settle(&mut st.cache) {
        tracing::warn!(%err, "エディタの確保を戻せませんでした");
    }
}

/// バージョンごとの計画から `rev` のものを取り出す。
fn take_plan(plans: &mut Vec<(Rev, Plan)>, rev: Rev) -> Option<Plan> {
    let at = plans.iter().position(|(r, _)| *r == rev)?;
    Some(plans.remove(at).1)
}

/// バージョンごとの計画に保持する（いちばん新しいものとして。古いものから捨てる）。
fn remember(plans: &mut Vec<(Rev, Plan)>, rev: Rev, plan: Plan) {
    plans.retain(|(r, _)| *r != rev);
    plans.push((rev, plan));
    while plans.len() > PLAN_LRU {
        plans.remove(0);
    }
}

/// 今の文書（仮の値を含む）の計画を用意する（保持していればそれ、なければ今の計画から差分で作る）。
pub(super) fn ensure_plan(e: &Engine, st: &mut State) -> Result<(), Issues> {
    st.sync_inputs_for_current();
    let rev = st.session.rev();
    if rev == st.plan_rev {
        return Ok(());
    }
    let plan = match take_plan(&mut st.plans, rev) {
        Some(plan) => plan,
        None => e.compile_snapshot(st.session.current(), &st.shapes, Some(&st.plan))?,
    };
    remember(&mut st.plans, rev, plan.clone());
    st.plan = plan;
    st.plan_rev = rev;
    Ok(())
}

/// ヘッドに編集操作を適用した文書で計画を作れるか確認してから、仮の値にする（`EditSession::preview_if`）。作れなければ拒否し、状態を
/// 変えない（前の仮の値・その計画・表示もそのまま）。作った計画はバージョンごとの計画に保持する。
pub(super) fn preview_checked(e: &Engine, st: &mut State, edit: Edit) -> Result<(), EngineError> {
    let (primary_pool, fixed_pool, shapes, prev) =
        (&st.primary_pool, &st.fixed_pool, &st.shapes, &st.plan);
    let (rev, plan) = st.session.preview_if(e, edit, |snap| {
        let snap_shapes = shapes_for_snapshot(primary_pool, fixed_pool, shapes, snap);
        e.compile_snapshot(snap, &snap_shapes, Some(prev))
            .map_err(EngineError::Invalid)
    })?;
    st.paint_stream = None;
    st.sync_inputs_for_current();
    remember(&mut st.plans, rev, plan.clone());
    st.plan = plan;
    st.plan_rev = rev;
    Ok(())
}

/// 今の文書（仮の値があればその続き、なければ確定したヘッド）に編集操作を重ねて計画を作れるか確認してから、
/// 仮の値を更新する（`EditSession::preview_continue_if`、M23 段 4）。作れなければ拒否し、状態は一切変えない。
pub(super) fn preview_continue_checked(
    e: &Engine,
    st: &mut State,
    edit: Edit,
) -> Result<(), EngineError> {
    let (primary_pool, fixed_pool, shapes, prev) =
        (&st.primary_pool, &st.fixed_pool, &st.shapes, &st.plan);
    let (rev, plan) = st.session.preview_continue_if(e, edit, |snap| {
        let snap_shapes = shapes_for_snapshot(primary_pool, fixed_pool, shapes, snap);
        e.compile_snapshot(snap, &snap_shapes, Some(prev))
            .map_err(EngineError::Invalid)
    })?;
    st.sync_inputs_for_current();
    remember(&mut st.plans, rev, plan.clone());
    st.plan = plan;
    st.plan_rev = rev;
    Ok(())
}

/// 確認してから確定する（仮の値で計画を作れたら、その仮の値を確定する。`commit` と同じ編集操作・同じまとめ方）。
/// 統合タイムラインの記録は呼び出し側で行う（通常の文書変更は [`commit_doc_checked`] を使う）。
pub(super) fn commit_checked(
    e: &Engine,
    st: &mut State,
    edit: Edit,
    mode: CommitMode,
) -> Result<Committed, EngineError> {
    preview_checked(e, st, edit)?;
    let c = st.session.commit_preview(mode)?;
    // まとめて前の編集操作に戻ったときは、その編集操作の計画（保持していなければ作る）
    ensure_plan(e, st).map_err(EngineError::Invalid)?;
    Ok(c)
}

/// 確認してから確定し、`Committed` の正確な結果（`merged` / `noop` / 消滅）を統合タイムラインへ記録する。
pub(super) fn commit_doc_checked(
    e: &Engine,
    st: &mut State,
    edit: Edit,
    mode: CommitMode,
) -> Result<Committed, EngineError> {
    let before_head = st.session.head_rev();
    let c = commit_checked(e, st, edit, mode)?;
    selection::record_doc_commit(st, before_head, c);
    Ok(c)
}

/// 描画の動作を 1 操作またはストリーム仮追記にする編集操作（[`Step::Paint`] / [`Step::PaintStream`] の `BackboneTail` 共用）：
/// メインチェーン末尾が有効な `paint.actions` ならそこへ追記、ほかならメインチェーン末尾に足す。
pub fn paint_edit(e: &Engine, head: &Snapshot, actions: Vec<Json>) -> Result<Edit, EngineError> {
    const OP: &str = "paint.actions";
    let chain = head.backbone_chain()?;
    if let Some(&last_id) = chain.last()
        && let Some(last) = head.node(last_id)
        && last.op == OP
        && last.enabled
    {
        return Ok(Edit::AppendItems {
            node: last.id,
            field: "actions".into(),
            items: actions,
        });
    }
    let v = e
        .registry()
        .current_version(OP)
        .ok_or_else(|| EngineError::Internal(format!("{OP} がありません")))?;
    Ok(Edit::AddNode {
        at: chain.len(),
        op: OP.into(),
        v,
        params: serde_json::json!({ "actions": actions }),
        seed: None,
        extra_inputs: Vec::new(),
    })
}

/// `Edit::RemoveNode` が `InputRole::Fixed` 入力を参照するノード（例：`adjust.lut_3d` やマスク付き
/// `adjust.lut_3d`）を消して未使用の `Fixed` スロットを残す場合、1 操作の原子的 `Edit::Replace`
/// （ノード削除＋未使用 `Fixed` 入力の整理）へ書き換える（M33b H1）。
fn rewrite_remove_fixed_node(e: &Engine, head: &Snapshot, node: NodeId) -> Option<Edit> {
    let fixed_ids: std::collections::BTreeSet<kura_engine::doc::InputId> = head
        .inputs()
        .iter()
        .filter(|s| matches!(s.role, kura_engine::doc::InputRole::Fixed { .. }))
        .map(|s| s.id)
        .collect();
    if fixed_ids.is_empty() {
        return None;
    }
    let used_in = |snap: &Snapshot| -> std::collections::BTreeSet<kura_engine::doc::InputId> {
        let mut used = std::collections::BTreeSet::new();
        for o in snap.outputs() {
            if let kura_engine::doc::PortRef::Input { id } = o.from {
                used.insert(id);
            }
        }
        for n in snap.nodes() {
            for &p in n.inputs {
                if let kura_engine::doc::PortRef::Input { id } = p {
                    used.insert(id);
                }
            }
        }
        used
    };
    let before_used = used_in(head);
    let g = head.to_graph();
    let mut tmp = kura_engine::session::EditSession::open(
        e,
        &g,
        kura_engine::Digest::default(),
        kura_engine::session::HistoryLimits::default(),
    )
    .ok()?;
    tmp.commit(e, Edit::RemoveNode { node }, CommitMode::Step)
        .ok()?;
    let after_used = used_in(tmp.head());
    let freed_fixed = fixed_ids
        .iter()
        .any(|id| before_used.contains(id) && !after_used.contains(id));
    if !freed_fixed {
        return None;
    }
    let mut pruned = tmp.head().to_graph();
    pruned.inputs = kura_engine::doc::retain_used_inputs(&pruned.inputs, &after_used);
    Some(Edit::Replace { graph: pruned })
}

/// プール内で完結する編集操作 1 つを適用する（[`Step::AutoAdjust`] はプール外で予算確保を伴うため呼び出し側で処理する）。
fn apply_one_step(e: &Engine, st: &mut State, step: Step) -> Result<Option<NodeId>, EngineError> {
    match step {
        Step::Commit { edit, mode } => {
            let explicit_cs = matches!(edit, Edit::SetWorkingColorSpace { .. });
            let edit =
                match layers::ops::compensate_effects_edit(st.session.head(), st.output, &edit)? {
                    Some(rewritten) => rewritten,
                    None => edit,
                };
            let edit = match &edit {
                Edit::RemoveNode { node } => {
                    rewrite_remove_fixed_node(e, st.session.head(), *node).unwrap_or(edit)
                }
                _ => edit,
            };
            let c = commit_doc_checked(e, st, edit, mode)?;
            if explicit_cs {
                st.explicit_color_space = true;
            }
            Ok(c.created)
        }
        Step::Preview { edit } => {
            let edit =
                match layers::ops::compensate_effects_edit(st.session.head(), st.output, &edit)? {
                    Some(rewritten) => rewritten,
                    None => edit,
                };
            let edit = match &edit {
                Edit::RemoveNode { node } => {
                    rewrite_remove_fixed_node(e, st.session.head(), *node).unwrap_or(edit)
                }
                _ => edit,
            };
            preview_checked(e, st, edit).map(|()| None)
        }
        Step::CommitPreview { mode } => {
            let before_head = st.session.head_rev();
            let stream_created = st
                .paint_stream
                .take()
                .filter(|s| st.session.is_provisional() && s.rev == st.session.rev())
                .and_then(|s| s.created);
            st.session.commit_preview(mode).and_then(|c| {
                ensure_plan(e, st).map_err(EngineError::Invalid)?;
                selection::record_doc_commit(st, before_head, c);
                let created = if c.noop {
                    None
                } else {
                    c.created.or(stream_created)
                };
                Ok(created)
            })
        }
        Step::CancelPreview => {
            st.paint_stream = None;
            st.session.cancel_preview();
            ensure_plan(e, st)
                .map_err(EngineError::Invalid)
                .map(|()| None)
        }
        Step::Undo => {
            st.paint_stream = None;
            st.session.undo();
            ensure_plan(e, st)
                .map_err(EngineError::Invalid)
                .map(|()| None)
        }
        Step::Redo => {
            st.paint_stream = None;
            st.session.redo();
            ensure_plan(e, st)
                .map_err(EngineError::Invalid)
                .map(|()| None)
        }
        Step::Seal => {
            st.paint_stream = None;
            st.session.seal();
            Ok(None)
        }
        Step::Handle { handle, node, mode } => {
            let chain = handle_chain(e, st, &handle, node);
            if let Some(err) = audio::solve::handle_blocked(st, &chain) {
                Err(err)
            } else {
                let output = st
                    .plan
                    .output_shapes()
                    .into_iter()
                    .find(|(id, _)| *id == st.output)
                    .map(|(_, s)| s);
                output
                    .ok_or_else(|| EngineError::Internal("文書に出力がありません".into()))
                    .and_then(|output| {
                        audio::handles::handle_edit(
                            e,
                            &chain,
                            &output,
                            st.session.head(),
                            &handle,
                            node,
                        )
                    })
                    .and_then(|edit| {
                        // 外したノードを修正する編集操作（引数と有効を 1 操作で替える Replace）は、続く同じノードの引数の編集操作（SetParams）
                        // と同じまとめのキーにする（数の欄からの merge の編集操作が 1 操作にまとまり、⌘Z 1 回で外す前に戻る）
                        let replace = matches!(edit, Edit::Replace { .. });
                        preview_checked(e, st, edit)?;
                        if let (true, Some(id)) = (replace, node) {
                            st.session.merge_preview_as_params(id);
                        }
                        match mode {
                            audio::handles::HandleMode::Preview => Ok(None),
                            audio::handles::HandleMode::Commit(m) => {
                                let before_head = st.session.head_rev();
                                let c = st.session.commit_preview(m)?;
                                ensure_plan(e, st).map_err(EngineError::Invalid)?;
                                selection::record_doc_commit(st, before_head, c);
                                Ok(c.created)
                            }
                        }
                    })
            }
        }
        Step::ApplyEqMatch { node, bands } => {
            use kura_engine::{Issue, IssueCode};
            let head = st.session.head();
            let Some(view) = head.node(node) else {
                return Err(EngineError::Invalid(Issues::one(Issue::error(
                    IssueCode::BadParams,
                    format!("ノード {} はありません", node.0),
                ))));
            };
            if view.op != "audio.eq" {
                return Err(EngineError::Invalid(Issues::one(Issue::error(
                    IssueCode::BadParams,
                    "このノードは audio.eq ではありません",
                ))));
            }
            let mut params = match view.params {
                kura_engine::session::ParamsView::Json(v) => v.clone(),
                kura_engine::session::ParamsView::Log { shell, .. } => shell.clone(),
            };
            match &mut params {
                Json::Object(map) => {
                    map.insert("bands".into(), bands);
                }
                _ => {
                    params = serde_json::json!({
                        "bands": bands,
                        "phase": "minimum",
                        "gainDb": 0.0,
                    });
                }
            }
            let edit = if view.enabled {
                Edit::SetParams { node, params }
            } else {
                let mut graph = head.to_graph();
                let Some(n) = graph.nodes.iter_mut().find(|n| n.id == node) else {
                    return Err(EngineError::Invalid(Issues::one(Issue::error(
                        IssueCode::BadParams,
                        format!("ノード {} はありません", node.0),
                    ))));
                };
                n.params = params;
                n.enabled = true;
                Edit::Replace { graph }
            };
            let c = commit_doc_checked(e, st, edit, CommitMode::Step)?;
            Ok(c.created)
        }
        Step::AutoAdjust { .. }
        | Step::WhiteBalancePick { .. }
        | Step::ApplyPreset { .. }
        | Step::ApplySelectionAdjust { .. }
        | Step::ApplySelectionFill { .. }
        | Step::ApplySelectionErase { .. }
        | Step::ApplySelectionCrop
        | Step::PaintNodeMask { .. }
        | Step::RemoveNodeMask { .. }
        | Step::UnifiedUndo
        | Step::UnifiedRedo
        | Step::Paint { .. }
        | Step::PaintStream { .. }
        | Step::AddPixelLayer { .. }
        | Step::AddImageLayer { .. }
        | Step::AddAdjustmentLayer { .. }
        | Step::AddGroupLayer { .. }
        | Step::RemoveLayer { .. }
        | Step::DuplicateLayer { .. }
        | Step::MoveLayer { .. }
        | Step::GroupLayers { .. }
        | Step::UngroupLayer { .. }
        | Step::SetLayerClipped { .. }
        | Step::SetLayerMeta { .. }
        | Step::SetLayerVisible { .. }
        | Step::SetLayerBlend { .. }
        | Step::AddLayerMask { .. }
        | Step::RemoveLayerMask { .. }
        | Step::SetLayerTransform { .. }
        | Step::MergeDown { .. }
        | Step::MergeLayers { .. }
        | Step::FlattenLayers
        | Step::SetLayerFreeTransform { .. }
        | Step::SetLayerWarp { .. }
        | Step::ApplyPerspective { .. }
        | Step::LiquifyStream { .. }
        | Step::TransformNodeMask { .. }
        | Step::WarpNodeMask { .. }
        | Step::TransformSelectedPixels { .. }
        | Step::AddTextLayer { .. }
        | Step::UpdateTextLayer { .. }
        | Step::AddShapeLayer { .. }
        | Step::UpdateShapeLayer { .. }
        | Step::ConvertShapeToPath { .. }
        | Step::SetLayerEffects { .. }
        | Step::RemoveLayerEffects { .. }
        | Step::WrapMaskedLayerForEffects { .. } => Err(EngineError::Internal(
            "この編集操作はプール外で処理します".into(),
        )),
    }
}

/// ハンドルの編集操作の下流の写像に使う時間の写像の連鎖。切り詰めは、今の文書（仮の値を含む）で対象のノードを外した計画の連鎖
/// （ハンドルの座標は対象を外した表示のもの：切り詰めのツールは対象を仮に外して入力を出している間に枠を出す。確定が
/// `[cancelPreview, handle]` でも `handle` だけでも同じに写像する。後ろに `end: null` の trim があると、対象の有無で下流の写像が
/// 変わる）。ほかのハンドルは今の計画の連鎖。
fn handle_chain(
    e: &Engine,
    st: &State,
    handle: &audio::handles::Handle,
    node: Option<NodeId>,
) -> Vec<kura_engine::render::TimeLink> {
    let now = || st.plan.time_chain(st.output).unwrap_or_default();
    let (audio::handles::Handle::Trim { .. }, Some(id)) = (handle, node) else {
        return now();
    };
    // 外している（ツールの途中）・ない（handle_edit が拒否する）なら今の計画
    match compile_without(e, st.session.current(), &st.shapes, id) {
        None => now(),
        Some(Ok(plan)) => plan.time_chain(st.output).unwrap_or_default(),
        Some(Err(issues)) => {
            // 外すと計画を作れない文書ではツールを開けない（仮に外す編集操作が拒否される）。今の計画で写像する
            tracing::debug!(?issues, "対象を外した文書の計画を作れません");
            now()
        }
    }
}

/// 文書 `doc` のコピーでノード `id` を外した（`enabled = false`）計画（文書は変えない。切り詰めのツールの写像・試聴の計画。
/// M17 段 6）。ノードがない・もう外してあれば None。
pub(crate) fn compile_without(
    e: &Engine,
    doc: &Snapshot,
    shapes: &BTreeMap<InputId, Shape>,
    id: NodeId,
) -> Option<Result<Plan, Issues>> {
    let mut g = doc.to_graph();
    match g.nodes.iter_mut().find(|n| n.id == id) {
        Some(n) if n.enabled => n.enabled = false,
        _ => return None,
    }
    Some(e.compile(&g, shapes))
}

/// 編集操作を適用して表示する（モジュールの説明）。`steps` が空なら表示だけ（[`view()`]）。
pub fn step(
    env: &EditorEnv<'_>,
    session: &str,
    steps: Vec<Step>,
    viewport: &Viewport,
) -> Result<StepOutcome, EditorError> {
    editor_of(env, session)?.run(env, steps, viewport)
}

/// 表示だけ（パン・ズーム・レベルの変更。保存の終わりもここで取得する）。
pub fn view(
    env: &EditorEnv<'_>,
    session: &str,
    viewport: &Viewport,
) -> Result<StepOutcome, EditorError> {
    step(env, session, Vec::new(), viewport)
}

/// スポイト：今の rev の等倍の計画の出力の 1 画素（キャンバスの座標）。画像の外は None。表示の要求ではないので、描いている
/// 途中の表示（編集操作・表示の要求）を止めず（`Latest` の世代を払い出さない。止めると、止めた要求の代わりの表示がどこからも
/// 返らない）、ロックを待ってから取得する。止まるのはエディタを閉じたときだけ（等倍の 1 画素なので軽い）。
pub fn sample(
    env: &EditorEnv<'_>,
    session: &str,
    frame: u32,
    x: i64,
    y: i64,
) -> Result<Option<Sampled>, EditorError> {
    let editor = editor_of(env, session)?;
    let mut guard = editor.lock_state();
    let st = guard.as_mut().ok_or(EditorError::NoSession)?;
    if st.plan_rev != st.session.rev() {
        return Err(EditorError::Invalid {
            message: "今の文書の計画を作れません".into(),
            issues: Vec::new(),
        });
    }
    let spec = EstimateSpec::new(0).all_inputs(&st.plan, Source::Held);
    let plan = st.plan.clone();
    let p_inputs = st.plan_inputs(&plan);
    if let Err(e) =
        editor
            .runtime
            .admit_preview(&plan, spec.clone(), &p_inputs, &mut st.cache, &mut st.lease)
    {
        let problem = editor.admit_problem(&plan, spec, st, e);
        settle(st);
        return Err(match problem.code {
            ProblemCode::TooLarge => EditorError::TooLarge(problem.message),
            _ => EditorError::Busy(problem.message),
        });
    }
    let at = SpoitAt {
        output: st.output,
        frame,
        x,
        y,
    };
    let (cache, mon) = (&mut st.cache, editor.cancel.as_ref());
    let r = editor
        .runtime
        .preview(|e| e.spoit(&plan, &p_inputs, cache, &at, mon));
    settle(st);
    match r {
        Ok(s) => Ok(s.map(|s| Sampled {
            rgba: s.rgba,
            index: s.index,
        })),
        Err(e) => Err(EditorError::from_engine("色を取得できません", e)),
    }
}
