//! 統合 `⌘Z` / `⇧⌘Z` タイムラインと編集ステップ後の選択同期。

use kura_engine::doc::NodeId;
use kura_engine::session::{Committed, Rev};
use kura_engine::{EngineError, NoMonitor};

use super::super::view::ImageViewport;
use super::super::{Editor, EditorError, State, ensure_plan};
use super::eval::evaluate_and_publish_or_clear;
use super::expr::{SELECTION_HISTORY_MAX, SelectionSummary};
use super::state::{
    ImageSizeStatus, TimelineEntry, auto_clear_for_size_change, clear_active_and_published,
    image_size_status,
};

// ===== 統合 `⌘Z` / `⇧⌘Z` タイムラインと、編集ステップ後の選択同期 =====

/// 通常の文書確定後に `Committed` の正確な結果（`noop` / `merged` / 初期値戻し消滅 / 新しい編集操作）を統合タイムラインへ記録する（C1）。
pub(in crate::edit::editor) fn record_doc_commit(
    st: &mut State,
    before_rev: Rev,
    committed: Committed,
) {
    if committed.noop {
        return;
    }
    if st.selection.sam_session.take().is_some() {
        st.selection.bump_change_seq();
    }
    st.selection.timeline_redo.clear();
    if committed.merged {
        if let Some(TimelineEntry::Doc {
            before_rev: prev_before,
            after_rev: prev_after,
        }) = st.selection.timeline_undo.back_mut()
            && *prev_after == before_rev
        {
            if *prev_before == committed.rev {
                // Merge で 1 つ前の編集操作と同じ内容に戻り、EditSession 側で直前エントリが消滅した
                st.selection.timeline_undo.pop_back();
            } else {
                *prev_after = committed.rev;
            }
            return;
        }
        // 防御：万一直前 Doc と突き合わせられなくても、古い rev へ戻った消滅時に偽エントリを追加しない
        if committed.rev < before_rev {
            return;
        }
    }
    st.selection.push_timeline(TimelineEntry::Doc {
        before_rev,
        after_rev: committed.rev,
    });
}

/// 通常の `Step::Undo` が実行された直後の統合タイムライン同期（適用直後の `Step::Undo` でも適用直前の選択を復元する）。
pub(in crate::edit::editor) fn on_direct_doc_undo(
    editor: &Editor,
    st: &mut State,
    before_rev: Rev,
    vp: &ImageViewport,
) {
    let after_rev = st.session.head_rev();
    if after_rev == before_rev {
        return;
    }
    if st.selection.sam_session.take().is_some() {
        st.selection.bump_change_seq();
    }
    if let Some(TimelineEntry::Apply {
        before_rev: br,
        after_rev: ar,
        saved,
        canvas,
    }) = st.selection.timeline_undo.back().cloned()
        && ar == before_rev
        && br == after_rev
    {
        if let Some(e) = st.selection.timeline_undo.pop_back() {
            st.selection.timeline_redo.push(e);
        }
        match image_size_status(st) {
            ImageSizeStatus::Exact(sz) if sz == canvas => {
                st.selection.provisional = None;
                st.selection.current = saved;
                st.selection.canvas = st.selection.current.as_ref().map(|_| canvas);
                st.selection.bump_change_seq();
                let _ = evaluate_and_publish_or_clear(editor, st, vp, &NoMonitor);
            }
            ImageSizeStatus::UnresolvedAtMost(_) => {
                // Dim::AtMost で未確定の rev：仮復元し、直後の self.render → sync_after_step で実寸を確定検証する
                st.selection.provisional = None;
                st.selection.current = saved;
                st.selection.canvas = st.selection.current.as_ref().map(|_| canvas);
                st.selection.eval = None;
                st.selection.bump_change_seq();
            }
            _ => {}
        }
        return;
    }
    if matches!(
        st.selection.timeline_undo.back(),
        Some(TimelineEntry::Doc {
            before_rev: br,
            after_rev: ar,
        }) if *ar == before_rev && *br == after_rev
    ) && let Some(e) = st.selection.timeline_undo.pop_back()
    {
        st.selection.timeline_redo.push(e);
    }
}

/// 通常の `Step::Redo` が実行された直後の統合タイムライン同期。
pub(in crate::edit::editor) fn on_direct_doc_redo(
    editor: &Editor,
    st: &mut State,
    before_rev: Rev,
) {
    let after_rev = st.session.head_rev();
    if after_rev == before_rev {
        return;
    }
    if st.selection.sam_session.take().is_some() {
        st.selection.bump_change_seq();
    }
    if matches!(
        st.selection.timeline_redo.last(),
        Some(TimelineEntry::Apply {
            before_rev: br,
            after_rev: ar,
            ..
        }) if *br == before_rev && *ar == after_rev
    ) && let Some(e) = st.selection.timeline_redo.pop()
    {
        st.selection.timeline_undo.push_back(e);
        clear_active_and_published(editor, st);
        return;
    }
    if matches!(
        st.selection.timeline_redo.last(),
        Some(TimelineEntry::Doc {
            before_rev: br,
            after_rev: ar,
        }) if *br == before_rev && *ar == after_rev
    ) && let Some(e) = st.selection.timeline_redo.pop()
    {
        st.selection.timeline_undo.push_back(e);
    }
}

/// `Step::UnifiedUndo`：選択範囲と文書の統合取り消し（`docs/editing.md` §21.5）。
pub(in crate::edit::editor) fn unified_undo(
    editor: &Editor,
    st: &mut State,
    vp: &ImageViewport,
) -> Result<Vec<NodeId>, EditorError> {
    if st.selection.sam_session.take().is_some() {
        st.selection.bump_change_seq();
    }
    if st.selection.provisional.take().is_some() {
        st.selection.bump_change_seq();
    }
    st.paint_stream = None;
    if st.session.cancel_preview().is_some() {
        editor
            .runtime
            .preview(|e| ensure_plan(e, st).map_err(EngineError::Invalid))
            .map_err(|e| EditorError::from_engine("仮の状態を取り消せません", e))?;
    }
    while let Some(entry) = st.selection.timeline_undo.pop_back() {
        match entry {
            TimelineEntry::Selection {
                before,
                after,
                canvas,
            } => {
                let canvas_ok = match image_size_status(st) {
                    ImageSizeStatus::Exact(sz) => sz == canvas,
                    ImageSizeStatus::UnresolvedAtMost(_) => st.selection.canvas == Some(canvas),
                    ImageSizeStatus::NotSingleImage => false,
                };
                if !canvas_ok {
                    // 古い寸法の選択エントリは安全に読み飛ばす
                    continue;
                }
                st.session.seal();
                st.selection.current = before.clone();
                st.selection.canvas = before.as_ref().map(|_| canvas);
                st.selection.bump_change_seq();
                if st.selection.undo_stack.pop_back().is_some() {
                    st.selection.redo_stack.push(after.clone());
                }
                st.selection.timeline_redo.push(TimelineEntry::Selection {
                    before,
                    after,
                    canvas,
                });
                let _ = evaluate_and_publish_or_clear(editor, st, vp, &NoMonitor);
                return Ok(Vec::new());
            }
            TimelineEntry::Apply {
                before_rev,
                after_rev,
                saved,
                canvas,
            } => {
                if !st.session.can_undo() || st.session.head_rev() != after_rev {
                    continue;
                }
                let undone = editor
                    .runtime
                    .preview(|e| {
                        let rev = st.session.undo();
                        ensure_plan(e, st).map_err(EngineError::Invalid)?;
                        Ok::<_, EngineError>(rev)
                    })
                    .map_err(|e| EditorError::from_engine("取り消せません", e))?;
                st.selection.timeline_redo.push(TimelineEntry::Apply {
                    before_rev,
                    after_rev,
                    saved: saved.clone(),
                    canvas,
                });
                if undone == Some(before_rev) {
                    match image_size_status(st) {
                        ImageSizeStatus::Exact(sz) if sz == canvas => {
                            st.selection.current = saved;
                            st.selection.canvas = st.selection.current.as_ref().map(|_| canvas);
                            st.selection.bump_change_seq();
                            let _ = evaluate_and_publish_or_clear(editor, st, vp, &NoMonitor);
                        }
                        ImageSizeStatus::UnresolvedAtMost(_) => {
                            st.selection.current = saved;
                            st.selection.canvas = st.selection.current.as_ref().map(|_| canvas);
                            st.selection.eval = None;
                            st.selection.bump_change_seq();
                        }
                        _ => {}
                    }
                }
                return Ok(Vec::new());
            }
            TimelineEntry::Doc {
                before_rev,
                after_rev,
            } => {
                if !st.session.can_undo() || st.session.head_rev() != after_rev {
                    continue;
                }
                editor
                    .runtime
                    .preview(|e| {
                        st.session.undo();
                        ensure_plan(e, st).map_err(EngineError::Invalid)
                    })
                    .map_err(|e| EditorError::from_engine("取り消せません", e))?;
                st.selection.timeline_redo.push(TimelineEntry::Doc {
                    before_rev,
                    after_rev,
                });
                return Ok(Vec::new());
            }
        }
    }
    // タイムラインが空でも文書履歴が残っていればそのまま文書 Undo へ繋ぐ
    if st.session.can_undo() {
        editor
            .runtime
            .preview(|e| {
                st.session.undo();
                ensure_plan(e, st).map_err(EngineError::Invalid)
            })
            .map_err(|e| EditorError::from_engine("取り消せません", e))?;
    }
    Ok(Vec::new())
}

/// `Step::UnifiedRedo`：選択範囲と文書の統合やり直し（`docs/editing.md` §21.5）。
pub(in crate::edit::editor) fn unified_redo(
    editor: &Editor,
    st: &mut State,
    vp: &ImageViewport,
) -> Result<Vec<NodeId>, EditorError> {
    if st.selection.sam_session.take().is_some() {
        st.selection.bump_change_seq();
    }
    if st.selection.provisional.take().is_some() {
        st.selection.bump_change_seq();
    }
    st.paint_stream = None;
    if st.session.cancel_preview().is_some() {
        editor
            .runtime
            .preview(|e| ensure_plan(e, st).map_err(EngineError::Invalid))
            .map_err(|e| EditorError::from_engine("仮の状態を取り消せません", e))?;
    }
    while let Some(entry) = st.selection.timeline_redo.pop() {
        match entry {
            TimelineEntry::Selection {
                before,
                after,
                canvas,
            } => {
                let canvas_ok = match image_size_status(st) {
                    ImageSizeStatus::Exact(sz) => sz == canvas,
                    ImageSizeStatus::UnresolvedAtMost(_) => {
                        st.selection.canvas.is_none_or(|c| c == canvas)
                    }
                    ImageSizeStatus::NotSingleImage => false,
                };
                if !canvas_ok {
                    continue;
                }
                st.session.seal();
                st.selection.current = after.clone();
                st.selection.canvas = after.as_ref().map(|_| canvas);
                st.selection.bump_change_seq();
                if st.selection.redo_stack.pop().is_some() {
                    if st.selection.undo_stack.len() >= SELECTION_HISTORY_MAX {
                        st.selection.undo_stack.pop_front();
                    }
                    st.selection.undo_stack.push_back(before.clone());
                }
                st.selection
                    .timeline_undo
                    .push_back(TimelineEntry::Selection {
                        before,
                        after,
                        canvas,
                    });
                let _ = evaluate_and_publish_or_clear(editor, st, vp, &NoMonitor);
                return Ok(Vec::new());
            }
            TimelineEntry::Apply {
                before_rev,
                after_rev,
                saved,
                canvas,
            } => {
                if !st.session.can_redo() || st.session.head_rev() != before_rev {
                    continue;
                }
                editor
                    .runtime
                    .preview(|e| {
                        st.session.redo();
                        ensure_plan(e, st).map_err(EngineError::Invalid)
                    })
                    .map_err(|e| EditorError::from_engine("やり直せません", e))?;
                st.selection.timeline_undo.push_back(TimelineEntry::Apply {
                    before_rev,
                    after_rev,
                    saved,
                    canvas,
                });
                clear_active_and_published(editor, st);
                return Ok(Vec::new());
            }
            TimelineEntry::Doc {
                before_rev,
                after_rev,
            } => {
                if !st.session.can_redo() || st.session.head_rev() != before_rev {
                    continue;
                }
                editor
                    .runtime
                    .preview(|e| {
                        st.session.redo();
                        ensure_plan(e, st).map_err(EngineError::Invalid)
                    })
                    .map_err(|e| EditorError::from_engine("やり直せません", e))?;
                st.selection.timeline_undo.push_back(TimelineEntry::Doc {
                    before_rev,
                    after_rev,
                });
                return Ok(Vec::new());
            }
        }
    }
    if st.session.can_redo() {
        editor
            .runtime
            .preview(|e| {
                st.session.redo();
                ensure_plan(e, st).map_err(EngineError::Invalid)
            })
            .map_err(|e| EditorError::from_engine("やり直せません", e))?;
    }
    Ok(Vec::new())
}

/// `Editor::run`（`edit_step` / `edit_view`）の描画後に選択範囲を同期して `StepOutcome.selection` を組む。
/// - 1 枚画像でなくなった（音声・フレーム列）、または確定した出力 0 の寸法が変わった → 自動クリア。
/// - `Dim::AtMost` で現在 `rev` の実寸が未確定（`Superseded`・`Failed` 等）のときは次回確定描画までクリアを保留する（M2）。
/// - 画素を読む選択（`Wand`・`ColorRange`）が有効かつ文書 rev が変わった → 最新出力 0 で再評価。
/// - 図形・ブラシのみの選択は寸法不変なら再評価 0 回・同じ `gen` のまま返す。
pub(in crate::edit::editor) fn sync_after_step(
    editor: &Editor,
    st: &mut State,
    vp: &ImageViewport,
) -> Option<SelectionSummary> {
    let full = match image_size_status(st) {
        ImageSizeStatus::NotSingleImage => {
            if st.selection.effective_expr().is_some()
                || !st.selection.undo_stack.is_empty()
                || !st.selection.redo_stack.is_empty()
            {
                auto_clear_for_size_change(editor, st);
            }
            return None;
        }
        ImageSizeStatus::UnresolvedAtMost(upper) => {
            // まだレベル 0 描画が確定していない Dim::AtMost rev では寸法不一致と誤認して履歴を消さない（M2）
            let fallback = st.selection.canvas.unwrap_or(upper);
            return Some(st.selection.summary(
                fallback,
                st.session.can_undo(),
                st.session.can_redo(),
            ));
        }
        ImageSizeStatus::Exact(full) => full,
    };
    if st
        .selection
        .sam_session
        .as_ref()
        .is_some_and(|s| s.base_doc_rev != st.session.rev() || s.base_canvas != full)
    {
        st.selection.sam_session = None;
        st.selection.bump_change_seq();
    }
    if let Some(prev_size) = st.selection.canvas
        && prev_size != full
    {
        auto_clear_for_size_change(editor, st);
    } else if let Some(expr) = st.selection.effective_expr() {
        let needs_reeval = match &st.selection.eval {
            None => true,
            Some(ev) => {
                ev.full != full || (expr.reads_image_pixels() && ev.rev != st.session.rev())
            }
        };
        if needs_reeval {
            let _ = evaluate_and_publish_or_clear(editor, st, vp, &NoMonitor);
        }
    }
    Some(
        st.selection
            .summary(full, st.session.can_undo(), st.session.can_redo()),
    )
}
