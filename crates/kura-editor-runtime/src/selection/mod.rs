//! 画像エディタの選択範囲（画面状態 `SelectionState`）・`kura://` マスク配信・適用コマンド（M21 段 4。docs/editing.md §21.5）。
//!
//! - 選択範囲は `EditSession`（文書の `rev`・`dirty`・下書き・保存対象）から完全に分離した画面状態として保持する（ADR-249 (8)）。
//! - 式木 [`SelectionExpr`] はそのまま `mask.*` ノード群へ 1:1 展開でき、出力 0 の等倍座標系で持つ。
//!   出力 0 の寸法が変わったとき（または 1 枚画像でなくなったとき）は自動でクリアする。
//! - 公開済みマスク（[`PublishedSelection`] および段 6 向け確定マスク [`PublishedMask`]）は `Editor::published` の短いロックだけに置き、
//!   `kura://` 配信（`/edit/{session}/selection/...`・`/edit/{session}/mask/...`）が重い描画のロックを待たないようにする。
//! - 選択操作と文書操作は統合 `⌘Z` / `⇧⌘Z` タイムライン（[`state::TimelineEntry`]）で一元管理し、選択の足し引き・適用直後の 1 回復元・
//!   選択維持中の文書編集取り消しを破綻なく連動させる。

mod apply;
mod eval;
mod expr;
mod mask_view;
mod state;
mod timeline;
mod transform;

pub use eval::selection_op;
pub use expr::{
    MaskViewInfo, MaskViewOutcome, SELECTION_HISTORY_MAX, SelectionCombineMode, SelectionExpr,
    SelectionOp, SelectionOpOutcome, SelectionRefineSummary, SelectionSummary,
};
pub use mask_view::mask_view;

#[allow(unused_imports)]
pub(super) use apply::ExpandedMaskGraph;
pub(super) use apply::{
    apply_selection_adjust, apply_selection_crop, apply_selection_erase, apply_selection_fill,
    check_masked_adjust_op, expand_expr_into_graph, finish_selection_apply, paint_node_mask,
    port_to_subgraph, remove_node_mask,
};
pub(super) use eval::{
    apply_fixed_mask_selection, apply_fixed_mask_selection_from_base, ensure_fixed_slot_in_graph,
    evaluate_selection_expr, restore_selection_expr,
};
#[allow(unused_imports)]
pub(super) use eval::{evaluate_and_publish_or_clear, scan_mask_tiles};
pub(super) use mask_view::{
    ensure_downstream_identity, ensure_downstream_identity_for_layer,
    ensure_downstream_identity_including,
};
pub(super) use state::{
    ImageSizeStatus, PUBLISHED_MASK_LRU, PUBLISHED_MASK_MAX_BYTES, PublishedMask,
    PublishedSelection, SamSelectionSession, SelectionState, image_size_status,
    require_single_image,
};
pub(super) use timeline::{
    on_direct_doc_redo, on_direct_doc_undo, record_doc_commit, sync_after_step, unified_redo,
    unified_undo,
};
pub(super) use transform::{transform_node_mask, transform_selected_pixels, warp_node_mask};
