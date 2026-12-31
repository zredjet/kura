//! 選択範囲の画面状態（`SelectionState`）・公開済みマスク・タイムライン項目・寸法検査。

use std::collections::{BTreeSet, VecDeque};

use kura_engine::doc::NodeId;
use kura_engine::geom::IRect;
use kura_engine::render::region::{PartialValue, VIEW_TILE};
use kura_engine::session::Rev;
use kura_engine::{Dim, Shape};

use super::super::view::shape_size;
use super::super::{Editor, EditorError, State};
use super::expr::{SELECTION_HISTORY_MAX, SelectionCombineMode, SelectionExpr, SelectionSummary};

/// 確定済みマスクブランチプレビューの公開 LRU 件数・バイト上限（段 6 サムネイル・オーバーレイ表示用。C2）。
pub(in crate::edit::editor) const PUBLISHED_MASK_LRU: usize = 16;
pub(in crate::edit::editor) const PUBLISHED_MASK_MAX_BYTES: u64 = 32 * 1024 * 1024;

/// `Editor::published` に置く公開済み選択範囲マスク（ロック非競合の配信用）。
#[derive(Clone)]
pub(in crate::edit::editor) struct PublishedSelection {
    pub(in crate::edit::editor) generation: u64,
    pub(in crate::edit::editor) level: u8,
    pub(in crate::edit::editor) value: PartialValue,
}

/// `Editor::published` に置く公開済み確定マスクブランチプレビュー（段 6 用）。
#[derive(Clone)]
pub(in crate::edit::editor) struct PublishedMask {
    pub(in crate::edit::editor) key: String,
    pub(in crate::edit::editor) node: NodeId,
    pub(in crate::edit::editor) level: u8,
    pub(in crate::edit::editor) bytes: u64,
    pub(in crate::edit::editor) value: PartialValue,
}

/// 統合 `⌘Z` / `⇧⌘Z` タイムラインの 1 操作。
#[derive(Debug, Clone)]
pub(super) enum TimelineEntry {
    /// 選択範囲だけの変化（文書は不変）。`canvas` は当時の出力 0 寸法。
    Selection {
        before: Option<SelectionExpr>,
        after: Option<SelectionExpr>,
        canvas: (u64, u64),
    },
    /// 通常の文書編集（選択範囲は不変）。
    Doc { before_rev: Rev, after_rev: Rev },
    /// 選択範囲の適用（`before_rev` → `after_rev` の文書変更と同時に選択を解除）。
    /// Undo で文書を戻すと同時に `saved`（寸法 `canvas`）を復元し、Redo で文書を進めて再び選択を解除する。
    Apply {
        before_rev: Rev,
        after_rev: Rev,
        saved: Option<SelectionExpr>,
        canvas: (u64, u64),
    },
}

/// 評価済み選択マスクのメタデータキャッシュ（`State` 内。実画素は `PublishedSelection` が持つ）。
#[derive(Debug, Clone)]
pub(super) struct EvalMeta {
    pub(super) generation: u64,
    pub(super) rev: Rev,
    pub(super) level: u8,
    pub(super) full: (u64, u64),
    pub(super) canvas: (u64, u64),
    pub(super) bounds: Option<IRect>,
    pub(super) tiles: Vec<[u32; 2]>,
    pub(super) empty: bool,
}

/// 進行中 SAM 2.1 クリック選択プロンプトセッションの基準選択スナップショット（M32b-3・H1）。
/// 複数クリック・負例クリック・ピン削除のたびに常に `combine(base_expr, SAM(allPoints))` を
/// 評価し、全ピン削除／クリア／`Esc` で元の選択 `base_expr`（`S0`）へ厳密復元する。
#[derive(Debug, Clone)]
pub(in crate::edit::editor) struct SamSelectionSession {
    pub(in crate::edit::editor) base_expr: Option<SelectionExpr>,
    pub(in crate::edit::editor) base_doc_rev: Rev,
    pub(in crate::edit::editor) base_canvas: (u64, u64),
    pub(in crate::edit::editor) combine: SelectionCombineMode,
}

/// `editor::State` 内に持つセッション外の選択状態。
#[derive(Debug, Default)]
pub(in crate::edit::editor) struct SelectionState {
    pub(super) current: Option<SelectionExpr>,
    pub(super) provisional: Option<SelectionExpr>,
    /// 進行中の SAM 2.1 クリック選択セッション基準選択（確定・外部操作・Undo/Redo・文書変更で破棄）。
    pub(in crate::edit::editor) sam_session: Option<SamSelectionSession>,
    /// 選択範囲が紐づく出力 0 の等倍寸法（寸法変化の自動クリア判定用）。
    pub(super) canvas: Option<(u64, u64)>,
    /// 選択範囲専用の軽量履歴（最大 `SELECTION_HISTORY_MAX = 32` 編集操作）。
    pub(super) undo_stack: VecDeque<Option<SelectionExpr>>,
    pub(super) redo_stack: Vec<Option<SelectionExpr>>,
    /// 統合 `⌘Z` / `⇧⌘Z` タイムライン。
    pub(super) timeline_undo: VecDeque<TimelineEntry>,
    pub(super) timeline_redo: Vec<TimelineEntry>,
    /// 公開マスクの単調増加世代番号（1 から開始）。
    pub(super) next_gen: u64,
    /// 選択範囲の変更を 1 回ごとに数える単調増加番号（Clear・Undo・Redo・Preview 変化も含め ML 推論の競合判定に使う。M26 段 3）。
    pub(super) change_seq: u64,
    /// 直近の評価結果メタデータ（`effective_expr` が `None` なら `None`）。
    pub(super) eval: Option<EvalMeta>,
}

impl SelectionState {
    pub(in crate::edit::editor) fn new() -> Self {
        Self::default()
    }

    pub(in crate::edit::editor) fn effective_expr(&self) -> Option<&SelectionExpr> {
        self.provisional.as_ref().or(self.current.as_ref())
    }

    pub(in crate::edit::editor) fn current_expr(&self) -> Option<&SelectionExpr> {
        self.current.as_ref()
    }

    /// 選択範囲の現在変更世代（ML 非同期推論中の選択変化を検出するために比較する。M26 段 3）。
    pub(in crate::edit::editor) fn change_seq(&self) -> u64 {
        self.change_seq
    }

    #[cfg(test)]
    pub(in crate::edit::editor) fn timeline_undo_len(&self) -> usize {
        self.timeline_undo.len()
    }

    /// 選択状態に変更が入ったことを記録する。
    pub(in crate::edit::editor) fn bump_change_seq(&mut self) {
        self.change_seq = self.change_seq.saturating_add(1);
    }

    /// 現在・仮・選択履歴・統合タイムラインのいずれかが参照する全 `FixedMask` ハッシュを集める（`BlobPin` 保護用。M26 段 3）。
    pub(in crate::edit::editor) fn referenced_fixed_hashes(&self) -> BTreeSet<[u8; 32]> {
        let mut out = BTreeSet::new();
        if let Some(e) = self.current.as_ref() {
            e.collect_fixed_hashes(&mut out);
        }
        if let Some(e) = self.provisional.as_ref() {
            e.collect_fixed_hashes(&mut out);
        }
        if let Some(e) = self.sam_session.as_ref().and_then(|s| s.base_expr.as_ref()) {
            e.collect_fixed_hashes(&mut out);
        }
        for e in self.undo_stack.iter().flatten() {
            e.collect_fixed_hashes(&mut out);
        }
        for e in self.redo_stack.iter().flatten() {
            e.collect_fixed_hashes(&mut out);
        }
        for entry in self.timeline_undo.iter().chain(self.timeline_redo.iter()) {
            match entry {
                TimelineEntry::Selection { before, after, .. } => {
                    if let Some(e) = before.as_ref() {
                        e.collect_fixed_hashes(&mut out);
                    }
                    if let Some(e) = after.as_ref() {
                        e.collect_fixed_hashes(&mut out);
                    }
                }
                TimelineEntry::Apply { saved, .. } => {
                    if let Some(e) = saved.as_ref() {
                        e.collect_fixed_hashes(&mut out);
                    }
                }
                TimelineEntry::Doc { .. } => {}
            }
        }
        out
    }

    pub(super) fn alloc_gen(&mut self) -> u64 {
        self.next_gen = self.next_gen.saturating_add(1).max(1);
        self.next_gen
    }

    pub(super) fn push_selection_undo(&mut self, prev: Option<SelectionExpr>) {
        if self.undo_stack.len() >= SELECTION_HISTORY_MAX {
            self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(prev);
        self.redo_stack.clear();
    }

    pub(super) fn push_timeline(&mut self, entry: TimelineEntry) {
        self.timeline_undo.push_back(entry);
        self.timeline_redo.clear();
        // 純粋な Selection エントリの保持数を SELECTION_HISTORY_MAX 以内に保つ（古い Selection から落とす）
        let mut sel_count = self
            .timeline_undo
            .iter()
            .filter(|e| matches!(e, TimelineEntry::Selection { .. }))
            .count();
        while sel_count > SELECTION_HISTORY_MAX {
            if let Some(pos) = self
                .timeline_undo
                .iter()
                .position(|e| matches!(e, TimelineEntry::Selection { .. }))
            {
                self.timeline_undo.remove(pos);
                sel_count -= 1;
            } else {
                break;
            }
        }
    }

    fn unified_can_undo(&self, session_can_undo: bool) -> bool {
        self.timeline_undo.iter().any(|e| match e {
            TimelineEntry::Selection { .. } => true,
            TimelineEntry::Doc { .. } | TimelineEntry::Apply { .. } => session_can_undo,
        }) || session_can_undo
    }

    fn unified_can_redo(&self, session_can_redo: bool) -> bool {
        self.timeline_redo.iter().any(|e| match e {
            TimelineEntry::Selection { .. } => true,
            TimelineEntry::Doc { .. } | TimelineEntry::Apply { .. } => session_can_redo,
        }) || session_can_redo
    }

    pub(in crate::edit::editor) fn summary(
        &self,
        st_full: (u64, u64),
        can_doc_undo: bool,
        can_doc_redo: bool,
    ) -> SelectionSummary {
        let active = self.effective_expr().is_some();
        let provisional = self.provisional.is_some();
        let refine = self
            .effective_expr()
            .map(SelectionExpr::top_refine)
            .unwrap_or_default();
        let (generation, level, full, canvas, bounds, tiles, empty) = match (&self.eval, active) {
            (Some(ev), true) => (
                ev.generation,
                ev.level,
                ev.full,
                ev.canvas,
                ev.bounds,
                ev.tiles.clone(),
                ev.empty,
            ),
            _ => (0, 0, st_full, st_full, None, Vec::new(), true),
        };
        SelectionSummary {
            active,
            provisional,
            generation,
            level,
            full,
            canvas,
            tile: VIEW_TILE,
            bounds,
            tiles,
            empty,
            refine,
            can_undo: !self.undo_stack.is_empty(),
            can_redo: !self.redo_stack.is_empty(),
            unified_can_undo: self.unified_can_undo(can_doc_undo),
            unified_can_redo: self.unified_can_redo(can_doc_redo),
        }
    }
}

/// 現在選択中・公開中のマスクをクリアし、`NodeCache` 外部登録と `lease.extra` も解放する。
pub(super) fn clear_active_and_published(editor: &Editor, st: &mut State) {
    if st.selection.current.is_some()
        || st.selection.provisional.is_some()
        || st.selection.sam_session.is_some()
    {
        st.selection.bump_change_seq();
    }
    st.selection.current = None;
    st.selection.provisional = None;
    st.selection.sam_session = None;
    st.selection.canvas = None;
    st.selection.eval = None;
    editor.clear_published_selection(st);
}

/// 出力 0 の寸法変化または非 1 枚画像化に伴い選択範囲と選択専用履歴を自動クリアする。
pub(super) fn auto_clear_for_size_change(editor: &Editor, st: &mut State) {
    clear_active_and_published(editor, st);
    st.selection.undo_stack.clear();
    st.selection.redo_stack.clear();
    // 旧寸法の純粋選択エントリが誤って新寸法へ復元されないよう掃除する（Apply エントリは旧バージョンへの Undo で寸法も戻るため残す）
    st.selection
        .timeline_undo
        .retain(|e| !matches!(e, TimelineEntry::Selection { .. }));
    st.selection
        .timeline_redo
        .retain(|e| !matches!(e, TimelineEntry::Selection { .. }));
}

/// 現在の出力 0 の 1 枚画像としての等倍実寸の確定状態（M2：`Dim::AtMost` の未描画 `rev` を区別する）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::edit::editor) enum ImageSizeStatus {
    /// 音声・フレーム列・出力欠損など 1 枚画像ではない。
    NotSingleImage,
    /// `Dim::Exact`、または `resolved_sizes` / 現行レベル 0 `st.view` で実寸が確定している。
    Exact((u64, u64)),
    /// `Dim::AtMost`（`image.trim_alpha` 等）で現在 `rev` のレベル 0 実寸がまだ未確定（値は上限寸法）。
    UnresolvedAtMost((u64, u64)),
}

pub(in crate::edit::editor) fn image_size_status(st: &State) -> ImageSizeStatus {
    let Some(shape) = st
        .plan
        .output_shapes()
        .into_iter()
        .find(|(id, _)| *id == st.output)
        .map(|(_, s)| s)
    else {
        return ImageSizeStatus::NotSingleImage;
    };
    match shape {
        Shape::Image {
            w: Dim::Exact(w),
            h: Dim::Exact(h),
            ..
        } => ImageSizeStatus::Exact((w, h)),
        Shape::Image { .. } => {
            if let Some(sz) = st.resolved_size(st.session.rev()) {
                return ImageSizeStatus::Exact(sz);
            }
            if st.view_rev == Some(st.session.rev())
                && let Some(view) = st.view.as_ref()
                && view.level() == 0
                && let Some(r) = view.value().frame_rect(0)
            {
                return ImageSizeStatus::Exact((u64::from(r.w), u64::from(r.h)));
            }
            ImageSizeStatus::UnresolvedAtMost(shape_size(&shape))
        }
        Shape::Frames { .. } | Shape::Audio { .. } | Shape::Font { .. } | Shape::Lut { .. } => {
            ImageSizeStatus::NotSingleImage
        }
    }
}

/// 現在の出力 0 が 1 枚の画像であれば等倍の寸法 `(w, h)` を返す（音声・フレーム列は `None`）。
fn current_image_size(st: &State) -> Option<(u64, u64)> {
    match image_size_status(st) {
        ImageSizeStatus::NotSingleImage => None,
        ImageSizeStatus::Exact(sz) | ImageSizeStatus::UnresolvedAtMost(sz) => Some(sz),
    }
}

/// 出力 0 が 1 枚の画像であることを要求し、等倍寸法 `(w, h)` と出力形を返す。
pub(in crate::edit::editor) fn require_single_image(
    st: &State,
) -> Result<((u64, u64), Shape), EditorError> {
    if st.plan_rev != st.session.rev() {
        return Err(EditorError::Invalid {
            message: "今の文書の計画を作れません".into(),
            issues: Vec::new(),
        });
    }
    let shape = st
        .plan
        .output_shapes()
        .into_iter()
        .find(|(id, _)| *id == st.output)
        .map(|(_, s)| s)
        .ok_or_else(|| EditorError::Invalid {
            message: "文書に出力がありません".into(),
            issues: Vec::new(),
        })?;
    if !matches!(shape, Shape::Image { .. }) {
        return Err(EditorError::Invalid {
            message: "選択範囲は 1 枚の画像にだけ使えます".into(),
            issues: Vec::new(),
        });
    }
    let size = current_image_size(st).ok_or_else(|| EditorError::Invalid {
        message: "選択範囲は 1 枚の画像にだけ使えます".into(),
        issues: Vec::new(),
    })?;
    Ok((size, shape))
}
